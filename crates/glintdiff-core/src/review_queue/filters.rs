//! What the Review Queue can be filtered by, in plain words, and the help both apps give while a
//! filter is written.
//!
//! [`KINDS`] is the one list. The parser in [`super::query`] reads a term by looking its name
//! and its value up here, so nothing can be typed that no help names, and nothing is offered
//! that the parser refuses. Everything else is made from it:
//!
//! - [`menu`]: the filters to pick, in groups, each with how many rows it would leave.
//! - [`Written`]: a text as its terms, for the chips, and what picking a filter or taking one
//!   out makes of the text. The text is the filter; nothing is kept beside it.
//! - [`complete`]: what can be typed at a place of the text, names first and then values.
//! - [`mistake`]: what is wrong with a text, where, and what would be right.
//!
//! Repositories, people, labels and branches come from the rows the queue holds ([`Listed`]).
//! Nothing here asks a host.

use std::collections::HashMap;
use std::ops::Range;

use crate::review_queue::query::{
    Filter, LocalKind, NumberRange, QueryError, SortKey, UserRef, ViewQuery, Why, parse_terms,
};
use crate::review_queue::text::clipped_line;
use crate::review_queue::{CiRollup, QueueRow, ReviewQueue, Reviewer};

/// One thing the queue can be filtered by, `ci:` for example.
#[derive(Debug)]
pub struct Kind {
    /// What is typed before the colon.
    pub name: &'static str,
    /// What it is called in the menu and on a chip.
    pub title: &'static str,
    /// What it finds, as one line.
    pub says: &'static str,
    pub(super) takes: Takes,
}

/// What stands after the colon.
#[derive(Debug)]
pub(super) enum Takes {
    /// One of these words.
    Words(&'static [Word]),
    /// An order: a word of the list, and `-asc` or `-desc` after it.
    Order,
    Author,
    Assignee,
    Team,
    Repository,
    Owner,
    Label,
    Branch,
    Lines,
    Files,
}

/// A value that is one of a few words.
#[derive(Debug)]
pub struct Word {
    pub word: &'static str,
    /// The filter in plain words, on a chip.
    pub label: &'static str,
    /// What it finds, as one line.
    pub says: &'static str,
    /// Other words somebody may type for it: they lead here, and are not values themselves.
    also: &'static [&'static str],
    pub(super) means: Filter,
}

const fn word(
    word: &'static str,
    label: &'static str,
    says: &'static str,
    also: &'static [&'static str],
    means: Filter,
) -> Word {
    Word {
        word,
        label,
        says,
        also,
        means,
    }
}

/// The orders `sort:` takes. Each goes from the most to the least, and with `-asc` the other
/// way.
pub(super) const ORDERS: [Order; 4] = [
    Order {
        word: "updated",
        key: SortKey::Updated,
        down: "Last changed first",
        up: "Longest unchanged first",
    },
    Order {
        word: "created",
        key: SortKey::Created,
        down: "Newest first",
        up: "Oldest first",
    },
    Order {
        word: "size",
        key: SortKey::Size,
        down: "Largest first",
        up: "Smallest first",
    },
    Order {
        word: "repo",
        key: SortKey::Repo,
        down: "By repository, Z to A",
        up: "By repository, A to Z",
    },
];

#[derive(Debug)]
pub(super) struct Order {
    pub(super) word: &'static str,
    pub(super) key: SortKey,
    down: &'static str,
    up: &'static str,
}

/// Every filter there is, the ones most asked for first.
pub static KINDS: [Kind; 20] = [
    Kind {
        name: "ci",
        title: "Checks",
        says: "What the checks came to",
        takes: Takes::Words(&[
            word(
                "passing",
                "Checks passing",
                "Every check passed",
                &["success", "succeeded", "green", "ok", "passed"],
                Filter::Ci(CiRollup::Passing),
            ),
            word(
                "failing",
                "Checks failing",
                "At least one check failed",
                &["failure", "error", "red", "broken", "failed"],
                Filter::Ci(CiRollup::Failing),
            ),
            word(
                "pending",
                "Checks running",
                "The checks are not done yet",
                &["running", "queued", "waiting"],
                Filter::Ci(CiRollup::Pending),
            ),
            word(
                "none",
                "No checks",
                "It has no checks",
                &["no", "missing"],
                Filter::Ci(CiRollup::None),
            ),
        ]),
    },
    Kind {
        name: "threads",
        title: "Conversations",
        says: "Whether review conversations are open",
        takes: Takes::Words(&[
            word(
                "resolved",
                "No open conversations",
                "Every conversation is resolved, or there are none",
                &["closed", "done", "none"],
                Filter::ThreadsResolved(true),
            ),
            word(
                "unresolved",
                "Open conversations",
                "At least one conversation is open",
                &["open"],
                Filter::ThreadsResolved(false),
            ),
        ]),
    },
    Kind {
        name: "why",
        title: "Why you were asked",
        says: "Why your review was asked for",
        takes: Takes::Words(&[
            word(
                "me",
                "Asked by name",
                "You were asked yourself",
                &["@me", "direct", "user"],
                Filter::Why(Why::Me),
            ),
            word(
                "team",
                "Asked through a team",
                "A team was asked",
                &["group"],
                Filter::Why(Why::Team),
            ),
            word(
                "codeowner",
                "Asked as code owner",
                "It changes code that you or your team own",
                &["owner", "codeowners", "code-owner"],
                Filter::Why(Why::CodeOwner),
            ),
        ]),
    },
    Kind {
        name: "author",
        title: "Author",
        says: "Opened by somebody; @me is you",
        takes: Takes::Author,
    },
    Kind {
        name: "repo",
        title: "Repository",
        says: "In one repository, written owner/name",
        takes: Takes::Repository,
    },
    Kind {
        name: "is",
        title: "State",
        says: "A draft, ready, opened by a bot, or snoozed",
        takes: Takes::Words(&[
            word(
                "draft",
                "Draft",
                "Still a draft",
                &["wip"],
                Filter::Draft(true),
            ),
            word(
                "ready",
                "Ready for review",
                "No draft any more",
                &["open"],
                Filter::Draft(false),
            ),
            word(
                "bot",
                "Opened by a bot",
                "Opened by a bot",
                &[],
                Filter::Bot,
            ),
            word(
                "snoozed",
                "Snoozed",
                "You snoozed it on this machine",
                &["hidden"],
                Filter::Snoozed,
            ),
        ]),
    },
    Kind {
        name: "label",
        title: "Label",
        says: "Has a label",
        takes: Takes::Label,
    },
    Kind {
        name: "size",
        title: "Size",
        says: "How many lines it changes",
        takes: Takes::Lines,
    },
    Kind {
        name: "files",
        title: "Files",
        says: "How many files it changes",
        takes: Takes::Files,
    },
    Kind {
        name: "local",
        title: "On this machine",
        says: "What this machine knows about it",
        takes: Takes::Words(&[
            word(
                "cloned",
                "Cloned here",
                "Its repository is cloned here",
                &["clone"],
                Filter::Local(LocalKind::Cloned),
            ),
            word(
                "started",
                "Review started here",
                "You reviewed a file of it or commented here",
                &["begun"],
                Filter::Local(LocalKind::Started),
            ),
            word(
                "drafts",
                "Has unsent comments",
                "It has comments here that are not sent",
                &["draft", "comments", "unsent"],
                Filter::Local(LocalKind::Drafts),
            ),
            word(
                "changed",
                "Changed since you opened it",
                "It has new commits since you opened it here",
                &["new", "updated"],
                Filter::Local(LocalKind::Changed),
            ),
        ]),
    },
    Kind {
        name: "re-review",
        title: "Review again",
        says: "Whether it changed since your review",
        takes: Takes::Words(&[
            word(
                "yes",
                "Changed since your review",
                "It has new commits since you reviewed it",
                &["true"],
                Filter::ReReview(true),
            ),
            word(
                "no",
                "Nothing new since your review",
                "You reviewed its last commit, or did not review it",
                &["false"],
                Filter::ReReview(false),
            ),
        ]),
    },
    Kind {
        name: "org",
        title: "Owner",
        says: "In any repository of one owner",
        takes: Takes::Owner,
    },
    Kind {
        name: "base",
        title: "Target branch",
        says: "To be merged into a branch",
        takes: Takes::Branch,
    },
    Kind {
        name: "assignee",
        title: "Assigned to",
        says: "Assigned to somebody; @me is you",
        takes: Takes::Assignee,
    },
    Kind {
        name: "review-requested",
        title: "Asked for your review",
        says: "Your review is asked for, by name or through a team",
        takes: Takes::Words(&[word(
            "@me",
            "Asked for your review",
            "Your review is asked for, by name or through a team",
            &["me"],
            Filter::ReviewRequestedMe,
        )]),
    },
    Kind {
        name: "user-review-requested",
        title: "Asked for your review by name",
        says: "Your review is asked for by name",
        takes: Takes::Words(&[word(
            "@me",
            "Asked for your review by name",
            "Your review is asked for by name",
            &["me"],
            Filter::UserReviewRequestedMe,
        )]),
    },
    Kind {
        name: "team-review-requested",
        title: "Asked team",
        says: "The review of one team is asked for, written org/team",
        takes: Takes::Team,
    },
    Kind {
        name: "reviewed-by",
        title: "Reviewed by you",
        says: "You reviewed it",
        takes: Takes::Words(&[word(
            "@me",
            "Reviewed by you",
            "You reviewed it",
            &["me"],
            Filter::ReviewedByMe,
        )]),
    },
    Kind {
        name: "in",
        title: "In your queue",
        says: IN_QUEUE,
        takes: Takes::Words(&[word(
            "queue",
            "In your queue",
            IN_QUEUE,
            &[],
            Filter::InQueue,
        )]),
    },
    Kind {
        name: "sort",
        title: "Order",
        says: "Which pull requests come first",
        takes: Takes::Order,
    },
];

/// Every row there is answers yes to it: it is for the query of a view, which has to say what to
/// list.
const IN_QUEUE: &str = "Only for a view: all you are asked to review or reviewed";
/// What a plain word finds.
pub const PLAIN_WORD: &str = "Any other word finds titles, repositories, authors and numbers";
/// How a filter is turned around.
pub const NEGATED: &str = "A - before a filter leaves out what it finds";

/// Names people try that lead to one of [`KINDS`].
const OTHER_NAMES: [(&str, &str); 22] = [
    ("check", "ci"),
    ("checks", "ci"),
    ("status", "ci"),
    ("build", "ci"),
    ("thread", "threads"),
    ("conversation", "threads"),
    ("conversations", "threads"),
    ("repository", "repo"),
    ("project", "repo"),
    ("user", "author"),
    ("by", "author"),
    ("from", "author"),
    ("owner", "org"),
    ("labels", "label"),
    ("tag", "label"),
    ("state", "is"),
    ("draft", "is"),
    ("lines", "size"),
    ("branch", "base"),
    ("target", "base"),
    ("order", "sort"),
    ("reviewer", "review-requested"),
];

/// The filter called `name`, whatever its case.
pub fn kind(name: &str) -> Option<&'static Kind> {
    KINDS
        .iter()
        .find(|kind| kind.name.eq_ignore_ascii_case(name))
}

impl Kind {
    pub(super) fn words(&self) -> &'static [Word] {
        match self.takes {
            Takes::Words(words) => words,
            _ => &[],
        }
    }

    pub(super) fn word(&self, value: &str) -> Option<&'static Word> {
        self.words()
            .iter()
            .find(|word| word.word.eq_ignore_ascii_case(value))
    }

    /// The words it takes as a sentence lists them, `draft, ready, bot and snoozed`.
    pub(super) fn word_list(&self) -> String {
        listed_words(self.words().iter().map(|word| word.word))
    }

    /// What can stand after the colon when nothing the queue holds helps: every word, or an
    /// example of what is written there, each with what it finds.
    fn examples(&self) -> Vec<(String, String)> {
        let example = |value: &str, says: &str| (value.to_string(), says.to_string());
        match &self.takes {
            Takes::Words(words) => words
                .iter()
                .map(|word| example(word.word, word.says))
                .collect(),
            Takes::Order => ORDERS
                .iter()
                .flat_map(|order| {
                    [
                        example(order.word, order.down),
                        (format!("{}-asc", order.word), order.up.to_string()),
                    ]
                })
                .collect(),
            Takes::Author | Takes::Assignee => vec![example("@me", "You")],
            Takes::Lines => vec![
                example("<50", "Fewer than 50 lines"),
                example("50..500", "50 to 500 lines"),
                example(">500", "More than 500 lines"),
            ],
            Takes::Files => vec![
                example("<5", "Fewer than 5 files"),
                example("5..20", "5 to 20 files"),
                example(">20", "More than 20 files"),
            ],
            Takes::Team | Takes::Repository | Takes::Owner | Takes::Label | Takes::Branch => {
                Vec::new()
            }
        }
    }

    /// The other words that lead to the value `value`.
    fn also(&self, value: &str) -> &'static [&'static str] {
        self.word(value).map_or(&[], |word| word.also)
    }
}

/// `a, b and c`.
pub(super) fn listed_words<'a>(words: impl Iterator<Item = &'a str>) -> String {
    let words: Vec<&str> = words.collect();
    match words.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        Some((last, _)) => (*last).to_string(),
        None => String::new(),
    }
}

// ----- What the queue holds ------------------------------------------------------------------

/// The repositories, people, labels and branches of the rows the queue holds, each with how
/// many of them have it, the most first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    repositories: Vec<(String, usize)>,
    owners: Vec<(String, usize)>,
    authors: Vec<(String, usize)>,
    assignees: Vec<(String, usize)>,
    labels: Vec<(String, usize)>,
    branches: Vec<(String, usize)>,
    teams: Vec<(String, usize)>,
}

impl Listed {
    /// Counts what `rows` hold.
    pub fn of<'a>(rows: impl IntoIterator<Item = &'a QueueRow>) -> Self {
        #[derive(Default)]
        struct Count(HashMap<String, (String, usize)>);
        impl Count {
            fn add(&mut self, value: &str) {
                if !value.is_empty() {
                    self.0
                        .entry(value.to_lowercase())
                        .or_insert_with(|| (value.to_string(), 0))
                        .1 += 1;
                }
            }
            fn done(self) -> Vec<(String, usize)> {
                let mut all: Vec<(String, usize)> = self.0.into_values().collect();
                all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                all
            }
        }
        let mut counts: [Count; 7] = Default::default();
        for QueueRow { item, .. } in rows {
            let [
                repositories,
                owners,
                authors,
                assignees,
                labels,
                branches,
                teams,
            ] = &mut counts;
            repositories.add(&item.key.repo_path);
            owners.add(item.key.repo_path.split('/').next().unwrap_or_default());
            authors.add(&item.author.login);
            branches.add(&item.base_ref);
            for assignee in &item.assignees {
                assignees.add(assignee);
            }
            for label in &item.labels {
                labels.add(label);
            }
            for request in &item.requested {
                if let Reviewer::Team(team) = &request.who {
                    teams.add(team);
                }
            }
        }
        let [
            repositories,
            owners,
            authors,
            assignees,
            labels,
            branches,
            teams,
        ] = counts.map(Count::done);
        Self {
            repositories,
            owners,
            authors,
            assignees,
            labels,
            branches,
            teams,
        }
    }

    fn values(&self, kind: &Kind) -> &[(String, usize)] {
        match kind.takes {
            Takes::Repository => &self.repositories,
            Takes::Owner => &self.owners,
            Takes::Author => &self.authors,
            Takes::Assignee => &self.assignees,
            Takes::Label => &self.labels,
            Takes::Branch => &self.branches,
            Takes::Team => &self.teams,
            Takes::Words(_) | Takes::Order | Takes::Lines | Takes::Files => &[],
        }
    }
}

/// `name:value` as it is typed, quoted where it has to be; `None` for a value that cannot be
/// typed, such as a label with a quotation mark in it.
fn term(name: &str, value: &str) -> Option<String> {
    if value.is_empty() || value.contains('"') || value.chars().any(char::is_control) {
        return None;
    }
    Some(if value.contains(char::is_whitespace) {
        format!("{name}:\"{value}\"")
    } else {
        format!("{name}:{value}")
    })
}

// ----- A text as its terms -------------------------------------------------------------------

/// One term of a text, read or not.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Part {
    pub(super) span: Range<usize>,
    pub(super) negated: bool,
    pub(super) read: std::result::Result<PartOf, QueryError>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum PartOf {
    Filter(Filter),
    Order(SortKey, bool),
}

/// A filter that is set, in plain words, to be shown and taken out again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chip {
    pub words: String,
    /// The term it is, as it is written.
    pub term: String,
    /// Its place among the terms, for [`Written::without`].
    pub index: usize,
}

/// A text as its terms. A term that cannot be read has no chip, and is dropped by whatever
/// writes the text again, but for one with a quote that is not closed: what is after the quote
/// was hardly meant to be in it.
#[derive(Clone, Debug)]
pub struct Written<'a> {
    text: &'a str,
    parts: Vec<Part>,
}

impl<'a> Written<'a> {
    pub fn read(text: &'a str) -> Self {
        Self {
            text,
            parts: parse_terms(text),
        }
    }

    fn readable(&self) -> impl Iterator<Item = (usize, &Part, &PartOf)> {
        self.parts
            .iter()
            .enumerate()
            .filter_map(|(index, part)| part.read.as_ref().ok().map(|read| (index, part, read)))
    }

    /// The filters that are set, in the order they are written. A plain word has no chip: it
    /// says itself what it looks for.
    pub fn chips(&self) -> Vec<Chip> {
        self.readable()
            .filter(|(_, _, read)| !matches!(read, PartOf::Filter(Filter::Bare(_))))
            .map(|(index, part, read)| {
                let words = clipped_line(&in_words(read), MAX_CHIP_CHARS);
                Chip {
                    words: if part.negated {
                        format!("Not: {words}")
                    } else {
                        words
                    },
                    term: self.text[part.span.clone()].to_string(),
                    index,
                }
            })
            .collect()
    }

    /// The filter of the terms that can be read, `None` where there is none: what the rows and
    /// the chips show while another term is still being typed or is a mistake.
    pub fn query(&self) -> Option<ViewQuery> {
        let readable = self.join(|_, _, _| true);
        if readable.is_empty() {
            return None;
        }
        ViewQuery::parse(&readable).ok()
    }

    /// The text without the term at `index`.
    pub fn without(&self, index: usize) -> String {
        self.with_open_quote(self.join(|at, _, _| at != index))
    }

    fn with_open_quote(&self, text: String) -> String {
        match self.open_quote() {
            Some(open) if text.is_empty() => open.to_string(),
            Some(open) => format!("{text} {open}"),
            None => text,
        }
    }

    fn join(&self, keep: impl Fn(usize, &Part, &PartOf) -> bool) -> String {
        let kept: Vec<&str> = self
            .readable()
            .filter(|(index, part, read)| keep(*index, part, read))
            .map(|(_, part, _)| &self.text[part.span.clone()])
            .collect();
        kept.join(" ")
    }

    /// The text with `name:` at its end, for a value to be typed there, and where the caret is
    /// then.
    pub fn with_name(&self, name: &str) -> (String, usize) {
        let text = self.text.trim_end();
        let (before, open) = match self.open_quote() {
            Some(open) => (text[..text.len() - open.len()].trim_end(), Some(open)),
            None => (text, None),
        };
        let mut written = before.to_string();
        if !written.is_empty() {
            written.push(' ');
        }
        written.push_str(name);
        written.push(':');
        let caret = written.len();
        if let Some(open) = open {
            written.push(' ');
            written.push_str(open);
        }
        (written, caret)
    }

    /// The last term where a quote in it is not closed. It runs to the end of the text, over
    /// terms that were not meant to be in it, so whatever writes the text again keeps it, and
    /// keeps it last.
    fn open_quote(&self) -> Option<&'a str> {
        let last = &self.text[self.parts.last()?.span.clone()];
        has_open_quote(last).then(|| last.trim_end())
    }

    fn has(&self, filter: &Filter) -> bool {
        self.readable()
            .any(|(_, part, read)| !part.negated && is_same(read, filter))
    }

    /// The text without what `filter` cannot stand beside: itself, and for a fact a pull
    /// request has one of, such as its repository, every other value of it.
    fn without_rivals(&self, filter: &Filter) -> String {
        self.join(|_, part, read| {
            part.negated
                || !(is_same(read, filter)
                    || matches!(read, PartOf::Filter(other) if is_same_fact(other, filter)))
        })
    }

    /// More than one value of a fact a pull request has one of is set, the fact `filter` is
    /// about.
    fn has_rivals(&self, filter: &Filter) -> bool {
        let mut values = self.readable().filter_map(|(_, part, read)| match read {
            PartOf::Filter(other) if !part.negated && is_same_fact(other, filter) => Some(other),
            _ => None,
        });
        let first = values.next();
        first.is_some_and(|first| values.any(|other| !is_same_filter(other, first)))
    }

    /// The text after `term` was picked: taken out when it is what is set, else added, in place
    /// of every other value of a fact a pull request has one of.
    pub fn toggled(&self, term: &str) -> String {
        let Some(filter) = one_filter(term) else {
            return self.text.to_string();
        };
        let rest = self.without_rivals(&filter);
        self.with_open_quote(if self.has(&filter) && !self.has_rivals(&filter) {
            rest
        } else if rest.is_empty() {
            term.to_string()
        } else {
            format!("{rest} {term}")
        })
    }
}

fn has_open_quote(text: &str) -> bool {
    text.matches('"').count() % 2 == 1
}

fn one_filter(term: &str) -> Option<Filter> {
    match parse_terms(term).pop()?.read.ok()? {
        PartOf::Filter(filter) => Some(filter),
        PartOf::Order(..) => None,
    }
}

fn is_same(read: &PartOf, filter: &Filter) -> bool {
    matches!(read, PartOf::Filter(read) if is_same_filter(read, filter))
}

fn is_same_filter(a: &Filter, b: &Filter) -> bool {
    match (a, b) {
        (Filter::Repo(a), Filter::Repo(b))
        | (Filter::Label(a), Filter::Label(b))
        | (Filter::Author(UserRef::Login(a)), Filter::Author(UserRef::Login(b))) => {
            a.eq_ignore_ascii_case(b)
        }
        (a, b) => a == b,
    }
}

/// Whether `other` is a value of the fact `filter` is about, one a pull request has one of.
fn is_same_fact(other: &Filter, filter: &Filter) -> bool {
    has_one_value(filter) && std::mem::discriminant(other) == std::mem::discriminant(filter)
}

/// Whether a pull request has one value of this fact, so that two of them find nothing.
fn has_one_value(filter: &Filter) -> bool {
    matches!(
        filter,
        Filter::Ci(_)
            | Filter::ThreadsResolved(_)
            | Filter::Draft(_)
            | Filter::Size(_)
            | Filter::Repo(_)
            | Filter::Author(_)
    )
}

const MAX_CHIP_CHARS: usize = 48;

/// A term in plain words.
fn in_words(read: &PartOf) -> String {
    let filter = match read {
        PartOf::Filter(filter) => filter,
        PartOf::Order(key, descending) => {
            return ORDERS
                .iter()
                .find(|order| order.key == *key)
                .map(|order| if *descending { order.down } else { order.up })
                .unwrap_or_default()
                .to_string();
        }
    };
    if let Some(word) = KINDS
        .iter()
        .flat_map(Kind::words)
        .find(|word| word.means == *filter)
    {
        return word.label.to_string();
    }
    let person = |who: &UserRef| match who {
        UserRef::Me => "you".to_string(),
        UserRef::Login(login) => login.clone(),
        UserRef::App(name) => format!("the app {name}"),
    };
    let range = |range: &NumberRange, of: &str| match range {
        NumberRange::Less(limit) => format!("Fewer than {limit} {of}"),
        NumberRange::Greater(limit) => format!("More than {limit} {of}"),
        NumberRange::Between(low, high) => format!("{low} to {high} {of}"),
    };
    match filter {
        Filter::Bare(text) => format!("“{text}”"),
        Filter::Repo(path) => format!("In {path}"),
        Filter::Org(owner) => format!("In any repository of {owner}"),
        Filter::Author(who) => format!("Opened by {}", person(who)),
        Filter::Assignee(who) => format!("Assigned to {}", person(who)),
        Filter::Label(name) => format!("Label {name}"),
        Filter::Base(branch) => format!("Into {branch}"),
        Filter::TeamReviewRequested(team) => format!("Asked team {team}"),
        Filter::Size(lines) => range(lines, "lines"),
        Filter::Files(files) => range(files, "files"),
        // Words of the list, found above.
        Filter::ReviewRequestedMe
        | Filter::UserReviewRequestedMe
        | Filter::ReviewedByMe
        | Filter::InQueue
        | Filter::Draft(_)
        | Filter::Bot
        | Filter::Snoozed
        | Filter::ThreadsResolved(_)
        | Filter::ReReview(_)
        | Filter::Ci(_)
        | Filter::Why(_)
        | Filter::Local(_) => String::new(),
    }
}

// ----- What can be typed ---------------------------------------------------------------------

/// One thing that can be typed at a place of the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// What is written: a name with its colon, or a whole term.
    pub insert: String,
    /// What it finds, as one line.
    pub says: String,
}

/// What can be typed at a place of the text, and the part of the text it takes the place of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Suggestions {
    range: Range<usize>,
    pub items: Vec<Suggestion>,
    /// Nothing is typed there yet: `items` are all the filters there are.
    pub everything: bool,
    /// The name before the colon is no filter: `items` say what it probably should be.
    pub corrects: bool,
}

/// At most this many values of one kind are suggested.
const MAX_VALUES: usize = 200;
/// At most this many values of one kind are suggested for a word without a name before it.
const MAX_VALUES_OF_A_WORD: usize = 5;

/// Every filter, by its name.
pub fn every_filter() -> Vec<Suggestion> {
    KINDS.iter().map(Kind::suggestion).collect()
}

impl Kind {
    /// The name as it is suggested; a name with a single value is written with it.
    fn suggestion(&self) -> Suggestion {
        Suggestion {
            insert: match self.words() {
                [only] => format!("{}:{}", self.name, only.word),
                _ => format!("{}:", self.name),
            },
            says: self.says.to_string(),
        }
    }

    /// The values that fit `typed`: the ones that start with it, then the ones that hold it or
    /// that it leads to.
    fn values(&self, typed: &str, listed: &Listed) -> Vec<Suggestion> {
        let typed = typed.to_lowercase();
        let mut all = self.examples();
        if let (Takes::Lines | Takes::Files, Ok(number)) = (&self.takes, typed.parse::<u64>()) {
            let of = match self.takes {
                Takes::Lines => "lines",
                _ => "files",
            };
            all = vec![
                (format!("<{number}"), format!("Fewer than {number} {of}")),
                (format!(">{number}"), format!("More than {number} {of}")),
            ];
        }
        all.extend(listed.values(self).iter().map(|(value, count)| {
            (
                value.clone(),
                format!("{value}, {} here", pull_requests(*count)),
            )
        }));
        let fit = |value: &str| {
            let value = value.to_lowercase();
            if value.starts_with(&typed) {
                Some(0)
            } else if value.contains(&typed)
                || matches!(self.takes, Takes::Lines | Takes::Files) && typed.parse::<u64>().is_ok()
                || self
                    .also(&value)
                    .iter()
                    .any(|also| also.starts_with(&typed))
            {
                Some(1)
            } else {
                None
            }
        };
        let mut fitting: Vec<(u8, Suggestion)> = all
            .into_iter()
            .filter_map(|(value, says)| {
                let fit = fit(&value)?;
                let insert = term(self.name, &value)?;
                Some((fit, Suggestion { insert, says }))
            })
            .collect();
        fitting.sort_by_key(|(fit, _)| *fit);
        fitting
            .into_iter()
            .map(|(_, suggestion)| suggestion)
            .take(MAX_VALUES)
            .collect()
    }
}

/// What can be typed at `caret` in `text`: the filters there are where nothing is typed yet,
/// the names and values a word can be the start of, and the values of a name.
pub fn complete(text: &str, caret: usize, listed: &Listed) -> Suggestions {
    let parts = parse_terms(text);
    let Some(part) = parts
        .iter()
        .find(|part| part.span.start <= caret && caret <= part.span.end)
    else {
        return Suggestions {
            range: caret..caret,
            items: every_filter(),
            everything: true,
            corrects: false,
        };
    };
    let Some(typed) = text.get(part.span.start..caret).filter(|t| !t.is_empty()) else {
        // Right before a term: whatever was written there would run into it.
        return Suggestions::default();
    };
    let negated = usize::from(typed.starts_with('-'));
    let range = part.span.start + negated..end_of_typed(text, part, caret);
    let whole = &text[range.clone()];
    let typed = &typed[negated..];
    if typed.starts_with('"') {
        return Suggestions::default();
    }
    let corrects = typed
        .split_once(':')
        .is_some_and(|(name, _)| kind(name).is_none());
    let mut items = match typed.split_once(':') {
        None if typed.is_empty() => every_filter(),
        None => of_a_word(typed, listed),
        Some((name, value)) => match kind(name) {
            Some(kind) => kind.values(value.trim_matches('"'), listed),
            None => instead_of(typed, listed)
                .map(|insert| Suggestion {
                    says: describe(&insert),
                    insert,
                })
                .into_iter()
                .collect(),
        },
    };
    // What is there already is no suggestion.
    items.retain(|item| !item.insert.eq_ignore_ascii_case(whole));
    Suggestions {
        range,
        items,
        everything: false,
        corrects,
    }
}

/// Where the term that is typed at `caret`, in `part` as the text is read, really ends. What
/// follows an open quote is read as part of the value, and so is a filter right after the
/// caret: neither is what is being typed. A name the caret is in is typed as a whole, also
/// where the rest of it is the name of another filter.
fn end_of_typed(text: &str, part: &Part, caret: usize) -> usize {
    let after = &text[caret..part.span.end];
    if !has_open_quote(&text[part.span.start..caret]) {
        let term = &text[part.span.start..part.span.end];
        let name_end = term
            .find([':', '"'])
            .filter(|&at| term[at..].starts_with(':'))
            .map(|at| part.span.start + at)
            .filter(|&at| caret <= at);
        // Without what an open quote after the caret runs over.
        let end = match name_end {
            _ if !has_open_quote(after) => part.span.end,
            Some(at) => at + 1,
            None => caret,
        };
        let name = |at: usize| text[part.span.start..at].trim_start_matches('-');
        if name_end.is_some_and(|at| kind(name(at)).is_some()) {
            return end;
        }
        let next = after.strip_prefix('-').unwrap_or(after);
        let is_filter = next
            .split_once(':')
            .is_some_and(|(name, _)| kind(name).is_some());
        return if is_filter { caret } else { end };
    }
    // The next quote closes this one where a value can end, and not where another one starts.
    let closes = after.find('"').filter(|&at| {
        let starts = |c: char| c.is_whitespace() || c == ':' || c == '-';
        let ends = after[at + 1..]
            .chars()
            .next()
            .or(text[part.span.end..].chars().next());
        !after[..at].ends_with(starts) && ends.is_none_or(char::is_whitespace)
    });
    closes.map_or(caret, |at| caret + at + 1)
}

fn describe(term: &str) -> String {
    Written::read(term)
        .chips()
        .pop()
        .map(|chip| chip.words)
        .unwrap_or_default()
}

/// What a word without a name before it can be the start of. It searches as it stands, too.
fn of_a_word(typed: &str, listed: &Listed) -> Vec<Suggestion> {
    let typed = typed.to_lowercase();
    let starts = |text: &str| {
        text.to_lowercase()
            .split(|c: char| c.is_whitespace())
            .any(|word| word.starts_with(&typed))
    };
    let (named, called): (Vec<&Kind>, Vec<&Kind>) = KINDS
        .iter()
        .filter(|kind| {
            kind.name.starts_with(&typed)
                || starts(kind.title)
                || OTHER_NAMES
                    .iter()
                    .any(|(other, name)| *name == kind.name && other.starts_with(&typed))
        })
        .partition(|kind| kind.name.starts_with(&typed));
    let mut items: Vec<Suggestion> = named
        .into_iter()
        .chain(called)
        .map(Kind::suggestion)
        .collect();
    for kind in &KINDS {
        for word in kind.words() {
            if word.word.starts_with(&typed)
                || word.also.iter().any(|also| also.starts_with(&typed))
                || starts(word.label)
            {
                items.push(Suggestion {
                    insert: format!("{}:{}", kind.name, word.word),
                    says: word.says.to_string(),
                });
            }
        }
    }
    if typed.chars().count() > 1 {
        for kind in &KINDS {
            if matches!(
                kind.takes,
                Takes::Repository | Takes::Author | Takes::Label | Takes::Team
            ) {
                items.extend(
                    kind.values(&typed, listed)
                        .into_iter()
                        .take(MAX_VALUES_OF_A_WORD),
                );
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    items.retain(|item| seen.insert(item.insert.clone()));
    items
}

impl Suggestions {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// `text` with the suggestion at `index` written in, and where the caret is then. A whole
    /// term at the end gets a space, so that the next one can be typed, and whatever follows
    /// stays apart from it.
    pub fn accept(&self, text: &str, index: usize) -> Option<(String, usize)> {
        let insert = &self.items.get(index)?.insert;
        let (before, after) = (text.get(..self.range.start)?, text.get(self.range.end..)?);
        let mut written = format!("{before}{insert}");
        // A name in the place of another keeps the value that is there.
        let is_name = insert.ends_with(':') && text[self.range.clone()].ends_with(':');
        if !insert.ends_with(':') && after.is_empty() {
            written.push(' ');
        }
        let caret = written.len();
        if !is_name && after.starts_with(|c: char| !c.is_whitespace()) {
            written.push(' ');
        }
        written.push_str(after);
        Some((written, caret))
    }
}

// ----- What is wrong -------------------------------------------------------------------------

/// Why a text cannot be used as a filter, where that is, and what would be right.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mistake {
    /// What is wrong.
    pub says: String,
    pub start: usize,
    pub end: usize,
    /// What to write in the place of the marked part.
    pub instead: Option<String>,
}

impl Mistake {
    /// What a button that puts it right says; `None` when nothing is known to be right.
    pub fn use_words(&self) -> Option<String> {
        self.instead
            .as_ref()
            .map(|right| match self.is_quoted(right) {
                true => format!("Look for the words {right}"),
                false => format!("Use {right}"),
            })
    }

    /// What is wrong and what would be right, where there is no button for it.
    pub fn sentence(&self) -> String {
        match &self.instead {
            Some(right) if self.is_quoted(right) => {
                format!("{} To look for these words, write {right}.", self.says)
            }
            Some(right) => format!("{} Did you mean {right}?", self.says),
            None => self.says.clone(),
        }
    }

    fn is_quoted(&self, right: &str) -> bool {
        right.trim_start_matches('-').starts_with('"')
    }

    /// `text` with the marked part put right.
    pub fn corrected(&self, text: &str) -> Option<String> {
        let instead = self.instead.as_ref()?;
        let (before, after) = (text.get(..self.start)?, text.get(self.end..)?);
        Some(format!("{before}{instead}{after}"))
    }
}

/// What is wrong with `text` as a filter, if anything is.
pub fn mistake(text: &str, listed: &Listed) -> Option<Mistake> {
    let error = ViewQuery::parse(text).err()?;
    Some(explained(
        text,
        error.message,
        error.start..error.end,
        listed,
    ))
}

/// The sentence `message` about the part `marked` of `text`, with what would be right there.
pub fn explained(text: &str, message: String, marked: Range<usize>, listed: &Listed) -> Mistake {
    // A text that can be read and still not be used, a view that says not what to list, has no
    // place that is wrong. Else it is the whole term, also where only a quote in it is open.
    let wrong = parse_terms(text)
        .into_iter()
        .find(|part| part.read.is_err())
        .map(|part| part.span);
    let instead = wrong
        .clone()
        .and_then(|wrong| instead_of(&text[wrong], listed));
    let marked = wrong.unwrap_or(marked);
    Mistake {
        says: message,
        start: marked.start,
        end: marked.end,
        instead,
    }
}

/// Whether the mistake in `text` is only that a term is not typed to its end: the caret is in a
/// quote that is still open, or at its end, its name is a filter's, and nothing stands after the
/// colon yet or something fits what does. It is not said yet.
pub fn is_being_typed(
    mistake: &Mistake,
    text: &str,
    caret: usize,
    suggestions: &Suggestions,
) -> bool {
    let in_quote =
        caret <= mistake.end && text.get(mistake.start..caret).is_some_and(has_open_quote);
    (in_quote || caret == mistake.end)
        && !suggestions.corrects
        && (in_quote
            || !suggestions.is_empty()
            || text
                .get(..caret)
                .is_some_and(|typed| typed.ends_with([':', '-'])))
}

/// What was probably meant by the term `bad`, which cannot be read.
fn instead_of(bad: &str, listed: &Listed) -> Option<String> {
    if bad.is_empty() || bad.chars().count() > 200 {
        return None;
    }
    let reads = |term: &str| {
        let parts = parse_terms(term);
        matches!(parts.as_slice(), [part] if part.read.is_ok())
    };
    let (sign, body) = match bad.strip_prefix('-') {
        Some(body) => ("-", body),
        None => ("", bad),
    };
    if has_open_quote(body) {
        return Some(format!("{bad}\"")).filter(|closed| reads(closed));
    }
    let (name, value) = body.split_once(':')?;
    let value = value.trim_matches('"');
    let (name, value) = match (name.to_lowercase().as_str(), value.to_lowercase().as_str()) {
        ("draft", "true" | "yes") => ("is", "draft"),
        ("draft", "false" | "no") => ("is", "ready"),
        _ => (name, value),
    };
    let Some(kind) = kind(name).or_else(|| kind_like(name)) else {
        return Some(format!("{sign}\"{body}\"")).filter(|quoted| reads(quoted));
    };
    let sign = match kind.takes {
        Takes::Order => "",
        _ => sign,
    };
    let with = |value: &str| {
        term(kind.name, value)
            .map(|term| format!("{sign}{term}"))
            .filter(|term| reads(term))
    };
    with(value).or_else(|| {
        kind.value_like(value, listed)
            .and_then(|value| with(&value))
    })
}

/// The filter somebody who typed `name` probably meant.
fn kind_like(name: &str) -> Option<&'static Kind> {
    let name = name.to_lowercase();
    if name.is_empty() {
        return None;
    }
    OTHER_NAMES
        .iter()
        .find(|(other, _)| *other == name)
        .and_then(|(_, right)| kind(right))
        .or_else(|| closest(&name, KINDS.iter().map(|kind| (kind.name, kind))))
}

impl Kind {
    /// The value somebody who typed `value` probably meant.
    fn value_like(&self, value: &str, listed: &Listed) -> Option<String> {
        let value = value.to_lowercase();
        match &self.takes {
            Takes::Words([only]) => Some(only.word.to_string()),
            Takes::Words(_) if value.is_empty() => None,
            Takes::Words(words) => words
                .iter()
                .find(|word| word.also.contains(&value.as_str()))
                .or_else(|| closest(&value, words.iter().map(|word| (word.word, word))))
                .map(|word| word.word.to_string()),
            Takes::Order => {
                let (key, way) = match value.rsplit_once('-') {
                    Some((key, way)) => (key, if way.starts_with('a') { "-asc" } else { "" }),
                    None => (value.as_str(), ""),
                };
                closest(key, ORDERS.iter().map(|order| (order.word, order)))
                    .map(|order| format!("{}{way}", order.word))
            }
            Takes::Author | Takes::Assignee => value.is_empty().then(|| "@me".to_string()),
            Takes::Repository | Takes::Team if value.is_empty() => None,
            Takes::Repository | Takes::Team => {
                let values = listed.values(self);
                let last = |full: &str| full.rsplit('/').next().unwrap_or_default().to_lowercase();
                values
                    .iter()
                    .find(|(full, _)| last(full) == value)
                    .or_else(|| {
                        values
                            .iter()
                            .find(|(full, _)| full.to_lowercase().contains(value.as_str()))
                    })
                    .map(|(full, _)| full.clone())
            }
            Takes::Lines | Takes::Files => range_like(&value),
            Takes::Owner | Takes::Label | Takes::Branch => None,
        }
    }
}

/// The range somebody who typed `value` probably meant: `50`, `<=50`, `50-500` and `500..50`
/// are not ranges the way they are written.
fn range_like(value: &str) -> Option<String> {
    let number = |text: &str| text.trim().parse::<u64>().ok();
    if let Some(limit) = value.strip_prefix("<=").and_then(number) {
        return Some(format!("<{}", limit.checked_add(1)?));
    }
    if let Some(limit) = value.strip_prefix(">=").and_then(number) {
        return Some(format!(">{}", limit.checked_sub(1)?));
    }
    if let Some(limit) = number(value) {
        return Some(format!("<{limit}"));
    }
    let (low, high) = value.split_once("..").or_else(|| value.split_once('-'))?;
    let (low, high) = (number(low)?, number(high)?);
    Some(format!("{}..{}", low.min(high), low.max(high)))
}

/// The one of `named` whose name is `typed` but for a slip: it starts with it, or is up to two
/// letters away.
fn closest<'a, T>(typed: &str, named: impl Iterator<Item = (&'a str, T)>) -> Option<T> {
    let length = typed.chars().count();
    if length == 0 || length > 40 {
        return None;
    }
    let allowed = match length {
        1 => 0,
        2 | 3 => 1,
        _ => 2,
    };
    named
        .filter_map(|(name, what)| {
            let away = letters_between(typed, name);
            let begins = length > 1 && (name.starts_with(typed) || typed.starts_with(name));
            (away <= allowed || begins).then_some((if begins { 0 } else { away }, what))
        })
        .min_by_key(|(away, _)| *away)
        .map(|(_, what)| what)
}

/// How many letters have to be added, taken out or changed to make `b` of `a`.
fn letters_between(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, a) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, b) in b.iter().enumerate() {
            let changed = diagonal + usize::from(a != *b);
            diagonal = row[j + 1];
            row[j + 1] = changed.min(row[j] + 1).min(row[j + 1] + 1);
        }
    }
    row[b.len()]
}

// ----- The filters to pick -------------------------------------------------------------------

/// `1 pull request`, `4 pull requests`.
fn pull_requests(count: usize) -> String {
    match count {
        1 => "1 pull request".to_string(),
        some => format!("{some} pull requests"),
    }
}

/// What is not known about the rows a count is not sure of.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NotKnown {
    checks: bool,
    conversations: bool,
    size: bool,
    review: bool,
    opened: bool,
    here: bool,
}

impl NotKnown {
    /// The fact `filter` asks for is one of them.
    pub(super) fn add(&mut self, filter: &Filter) {
        match filter {
            Filter::Ci(_) => self.checks = true,
            Filter::ThreadsResolved(_) => self.conversations = true,
            Filter::Size(_) | Filter::Files(_) => self.size = true,
            Filter::ReReview(_) => self.review = true,
            Filter::Local(LocalKind::Changed) => self.opened = true,
            Filter::Local(_) => self.here = true,
            _ => {}
        }
    }

    pub(super) fn join(&mut self, other: Self) {
        self.checks |= other.checks;
        self.conversations |= other.conversations;
        self.size |= other.size;
        self.review |= other.review;
        self.opened |= other.opened;
        self.here |= other.here;
    }

    /// Why it is not known, and what becomes of the rows.
    fn sentence(self) -> Option<String> {
        let from_host = [
            (self.checks, "checks"),
            (self.conversations, "conversations"),
            (self.size, "size"),
            (self.review, "your last review"),
        ];
        let from_host = listed_words(
            from_host
                .iter()
                .filter(|(missing, _)| *missing)
                .map(|(_, fact)| *fact),
        );
        let mut says = Vec::new();
        if !from_host.is_empty() {
            says.push(format!("Not read from the host yet: {from_host}."));
        }
        if self.opened {
            says.push(
                "Never opened here, or not cloned here, so what is new cannot be told.".to_string(),
            );
        }
        if self.here {
            says.push("The repositories of this machine are not looked through yet.".to_string());
        }
        (!says.is_empty()).then(|| {
            says.push("Such rows stay in the list until it is known.".to_string());
            says.join(" ")
        })
    }
}

/// How many rows a filter would leave.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Leaves {
    pub rows: usize,
    /// The ones among them it cannot answer for, because the fact is not known yet.
    pub unknown: usize,
    /// What is not known about those.
    pub(super) why: NotKnown,
}

impl Leaves {
    /// Why some of them are not known; `None` while all are.
    pub fn why_not_known(&self) -> Option<String> {
        self.why.sentence()
    }

    /// `3`, or `3 · 2 not known`, where there is little room.
    pub fn short(&self) -> String {
        match self.unknown {
            0 => self.rows.to_string(),
            all if all == self.rows => format!("{all} not known"),
            some => format!("{} · {some} not known", self.rows),
        }
    }

    /// `3`, or `3, 2 of them not known yet`.
    pub fn words(&self) -> String {
        match self.unknown {
            0 => self.rows.to_string(),
            all if all == self.rows => format!("{all}, not known yet"),
            some => format!("{}, {some} of them not known yet", self.rows),
        }
    }
}

/// A filter to pick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// What it is called in its group.
    pub label: String,
    /// What it is as text.
    pub term: String,
    pub picked: bool,
    pub leaves: Leaves,
}

/// The filters to pick that are about one thing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub title: &'static str,
    /// The name of the filter, to type another value of it.
    pub name: &'static str,
    /// A pull request has one of these, so one is picked at a time and picking another takes
    /// its place. Where it is not so, a row has to have every one that is picked.
    pub one_of: bool,
    pub choices: Vec<Choice>,
    /// How many more values the queue holds that are not among `choices`.
    pub more: usize,
    /// More than one of what a pull request has one of is set by hand. No choice is picked then:
    /// none of them is what the text means, and picking one settles it.
    pub clash: bool,
}

impl Group {
    /// What picking several of them means, where that can be done, or that several are set where
    /// it cannot.
    pub fn note(&self) -> Option<&'static str> {
        match (self.one_of, self.clash) {
            (false, _) => Some("all you pick"),
            (true, true) => Some("more than one is set"),
            (true, false) => None,
        }
    }
}

/// The filters to pick, and what the ones that are picked leave.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Menu {
    pub groups: Vec<Group>,
    /// The rows the filter as it is written leaves.
    pub left: Leaves,
    /// The rows of the view without it.
    pub all: usize,
    filtered: bool,
    /// The filter shows snoozed rows, which are not among `all`.
    brings_in: bool,
}

impl Menu {
    /// `2 of 4 pull requests`, or `4 pull requests` while nothing is filtered or the ones that
    /// are left are not of the view's.
    pub fn result(&self) -> String {
        match (self.filtered, self.brings_in) {
            (true, false) => format!("{} of {}", self.left.rows, pull_requests(self.all)),
            (true, true) => pull_requests(self.left.rows),
            (false, _) => pull_requests(self.all),
        }
    }
}

/// At most this many repositories, authors or labels are filters to pick; the rest are typed,
/// with the list to help.
const MAX_LISTED_CHOICES: usize = 5;

/// The groups of the menu: what each is called, its filter, and its values with what they are
/// called there. A group without values takes them from the queue's rows.
#[allow(clippy::type_complexity)]
const MENU: [(&str, &str, &[(&str, &str)]); 9] = [
    (
        "Checks",
        "ci",
        &[
            ("failing", "Failing"),
            ("passing", "Passing"),
            ("pending", "Running"),
        ],
    ),
    (
        "Conversations",
        "threads",
        &[("unresolved", "Open"), ("resolved", "All resolved")],
    ),
    (
        "Why you were asked",
        "why",
        &[
            ("me", "Me, by name"),
            ("team", "My team"),
            ("codeowner", "Code owner"),
        ],
    ),
    ("Repository", "repo", &[]),
    ("Author", "author", &[]),
    ("Label", "label", &[]),
    (
        "Size",
        "size",
        &[
            ("<50", "Small, under 50 lines"),
            ("50..500", "Medium, 50 to 500"),
            (">500", "Large, over 500"),
        ],
    ),
    (
        "Draft or ready",
        "is",
        &[("ready", "Ready for review"), ("draft", "Draft")],
    ),
    (
        "On this machine",
        "local",
        &[
            ("changed", "Changed since you opened it"),
            ("drafts", "Has unsent comments"),
            ("cloned", "Cloned here"),
        ],
    ),
];

/// The filters to pick for `view`, with `text` as the filter that is set. Every count is of the
/// rows the queue holds: no host is asked.
pub fn menu(queue: &ReviewQueue, view: &ViewQuery, text: &str) -> Menu {
    let written = Written::read(text);
    let rows = queue.rows(view, None);
    let listed = Listed::of(rows.iter().map(|shown| shown.row));
    let mut groups: Vec<Group> = MENU
        .iter()
        .map(|&(title, name, fixed)| {
            let choice = |value: &str, label: &str| {
                let term = term(name, value)?;
                let picked = written.has(&one_filter(&term)?);
                Some(Choice {
                    label: label.to_string(),
                    term,
                    picked,
                    leaves: Leaves::default(),
                })
            };
            let mut choices: Vec<Choice> = fixed
                .iter()
                .filter_map(|(value, label)| choice(value, label))
                .collect();
            let mut more = 0;
            if let Some(kind) = kind(name).filter(|_| fixed.is_empty()) {
                for (value, _) in listed.values(kind) {
                    match choice(value, &clipped_line(value, MAX_CHIP_CHARS)) {
                        Some(choice) if choices.len() < MAX_LISTED_CHOICES || choice.picked => {
                            choices.push(choice);
                        }
                        Some(_) => more += 1,
                        None => {}
                    }
                }
            }
            let filters: Vec<Filter> = choices
                .iter()
                .filter_map(|choice| one_filter(&choice.term))
                .collect();
            let clash = filters.iter().any(|filter| written.has_rivals(filter));
            for choice in choices.iter_mut().filter(|_| clash) {
                choice.picked = false;
            }
            Group {
                title,
                name,
                one_of: filters.iter().all(has_one_value),
                choices,
                more,
                clash,
            }
        })
        .collect();

    // Counted once per text a choice is added to: that is one for most of them.
    let mut beside: HashMap<String, Vec<(usize, usize, ViewQuery)>> = HashMap::new();
    for (g, group) in groups.iter().enumerate() {
        for (c, choice) in group.choices.iter().enumerate() {
            if let (Some(filter), Ok(query)) =
                (one_filter(&choice.term), ViewQuery::parse(&choice.term))
            {
                beside
                    .entry(written.without_rivals(&filter))
                    .or_default()
                    .push((g, c, query));
            }
        }
    }
    for (rest, choices) in beside {
        let Ok(rest) = ViewQuery::parse(&rest) else {
            continue;
        };
        let queries: Vec<&ViewQuery> = choices.iter().map(|(_, _, query)| query).collect();
        let counted = queue.leaves(view, &rest, &queries);
        for ((g, c, _), leaves) in choices.iter().zip(counted) {
            groups[*g].choices[*c].leaves = leaves;
        }
    }
    let set = written.join(|_, _, read| matches!(read, PartOf::Filter(_)));
    let query = ViewQuery::parse(&set).ok();
    let left = match (ViewQuery::parse(""), &query) {
        (Ok(nothing), Some(set)) => queue.leaves(view, &nothing, &[set]).pop(),
        _ => None,
    };
    Menu {
        groups,
        left: left.unwrap_or_default(),
        all: rows.len(),
        filtered: !set.is_empty(),
        brings_in: !view.shows_snoozed() && query.is_some_and(|set| set.shows_snoozed()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_queue::sample::{SampleQueue, sample_queue};

    fn listed() -> Listed {
        let queue = sample_queue(SampleQueue::Rows);
        Listed::of(queue.all_rows())
    }

    fn inserts(text: &str) -> Vec<String> {
        complete(text, text.len(), &listed())
            .items
            .into_iter()
            .map(|item| item.insert)
            .collect()
    }

    fn right(text: &str) -> Option<String> {
        mistake(text, &listed()).and_then(|mistake| mistake.corrected(text))
    }

    /// Every lowercase word of the parser's source and of this list, and what else could be
    /// typed before or after a colon.
    fn words_of_the_source() -> std::collections::BTreeSet<String> {
        [include_str!("query.rs"), include_str!("filters.rs")]
            .iter()
            .flat_map(|source| {
                source.split(|c: char| !(c.is_ascii_lowercase() || c == '-' || c == '@'))
            })
            .map(|word| word.trim_matches('-').to_string())
            .filter(|word| !word.is_empty())
            .collect()
    }

    #[test]
    fn the_help_lists_every_filter_the_parser_reads_and_no_other() {
        let words = words_of_the_source();
        assert!(words.len() > 300, "the sources are read");
        let mut read = std::collections::BTreeSet::new();
        for name in &words {
            for value in ["@me", "queue", "yes", "me", "draft", "resolved", "failing"]
                .into_iter()
                .chain(["cloned", "updated", "acme/app", "<5", "anything"])
            {
                if ViewQuery::parse(&format!("{name}:{value}")).is_ok() {
                    read.insert(name.as_str());
                }
            }
        }
        let listed: std::collections::BTreeSet<&str> = KINDS.iter().map(|kind| kind.name).collect();
        assert_eq!(read, listed);

        // A filter that takes a word takes the ones the help lists.
        for kind in KINDS.iter().filter(|kind| !kind.words().is_empty()) {
            let read: std::collections::BTreeSet<&str> = words
                .iter()
                .filter(|value| ViewQuery::parse(&format!("{}:{value}", kind.name)).is_ok())
                .map(String::as_str)
                .collect();
            let listed = kind.words().iter().map(|word| word.word).collect();
            assert_eq!(read, listed, "{}:", kind.name);
        }
    }

    #[test]
    fn whatever_the_help_offers_is_read_and_has_words() {
        let listed = listed();
        for kind in &KINDS {
            let values = kind.values("", &listed);
            assert!(!values.is_empty(), "{}: offers nothing", kind.name);
            for value in values {
                let query = ViewQuery::parse(&value.insert);
                assert!(query.is_ok(), "{}: {query:?}", value.insert);
                let chips = Written::read(&value.insert).chips();
                assert_eq!(chips.len(), 1, "{}", value.insert);
                assert!(!chips[0].words.is_empty(), "{}", value.insert);
                assert!(!value.says.is_empty(), "{}", value.insert);
            }
            assert!(!kind.says.is_empty() && !kind.title.is_empty());
        }
        for (_, name) in OTHER_NAMES {
            assert!(kind(name).is_some(), "{name}");
        }
        for (_, name, values) in MENU {
            for (value, _) in values {
                assert!(ViewQuery::parse(&format!("{name}:{value}")).is_ok());
            }
        }
    }

    /// The table of the documentation is the third place that names the filters.
    #[test]
    fn the_documentation_names_the_same_filters() {
        let docs = include_str!("../../../../docs/configuration.md");
        let table = docs
            .split("### View queries")
            .nth(1)
            .and_then(|rest| rest.split("\n### ").next())
            .unwrap();
        for kind in &KINDS {
            assert!(
                table.contains(&format!("`{}:", kind.name)),
                "{}:",
                kind.name
            );
            for word in kind.words() {
                let term = format!("`{}:{}`", kind.name, word.word);
                assert!(table.contains(&term), "{term}");
            }
        }
        for line in table.lines().filter(|line| line.starts_with("| `")) {
            let first = line.split('|').nth(1).unwrap();
            for name in first.split('`').filter_map(|code| code.split_once(':')) {
                assert!(kind(name.0).is_some(), "{}:", name.0);
            }
        }
    }

    #[test]
    fn an_empty_line_lists_every_filter_and_typing_narrows_names_and_then_values() {
        let all = complete("", 0, &listed());
        assert!(all.everything);
        assert_eq!(all.items.len(), KINDS.len());
        assert_eq!(all.accept("", 0), Some(("ci:".to_string(), 3)));

        assert_eq!(
            inserts("ci:"),
            ["ci:passing", "ci:failing", "ci:pending", "ci:none"]
        );
        assert_eq!(inserts("ci:f"), ["ci:failing"]);
        assert_eq!(inserts("ci:run"), ["ci:pending"]);
        assert!(inserts("ci:failing").is_empty(), "it is there already");
        assert!(inserts("re").contains(&"repo:".to_string()));
        assert!(inserts("re").contains(&"re-review:".to_string()));
        assert_eq!(inserts("reviewed")[0], "reviewed-by:@me");
        // A name that starts with what is typed comes before one that is about it.
        assert_eq!(inserts("review")[0], "review-requested:@me");
        // What somebody would call it leads to it.
        assert!(inserts("fail").contains(&"ci:failing".to_string()));
        assert!(inserts("checks").contains(&"ci:".to_string()));
        assert!(inserts("unsent").contains(&"local:drafts".to_string()));
        // What the queue holds.
        assert!(inserts("repo:").contains(&"repo:acme/app".to_string()));
        assert_eq!(inserts("repo:web"), ["repo:acme/web"]);
        assert!(inserts("mari").contains(&"author:maria".to_string()));
        assert_eq!(inserts("author:")[0], "author:@me");
        assert_eq!(inserts("size:80"), ["size:<80", "size:>80"]);
        assert!(inserts("xyzzy").is_empty(), "a plain word");
        assert!(inserts("\"ci").is_empty(), "quoted words are words");
    }

    #[test]
    fn a_suggestion_takes_the_place_of_the_term_at_the_caret_alone() {
        let text = "repo:acme/app ci:f draft";
        let caret = "repo:acme/app ci:f".len();
        let found = complete(text, caret, &listed());
        assert_eq!(
            found.accept(text, 0),
            Some((
                "repo:acme/app ci:failing draft".to_string(),
                "repo:acme/app ci:failing".len()
            ))
        );
        let found = complete("-ci:p", 5, &listed());
        assert_eq!(
            found.accept("-ci:p", 0),
            Some(("-ci:passing ".to_string(), 12))
        );
        // After a space the next filter starts; right before a term nothing does.
        assert!(complete("ci:failing ", 11, &listed()).everything);
        assert!(complete("ci:failing", 0, &listed()).is_empty());
        // Any caret and any text is taken.
        let text = "é label:\"ü x -\" \"";
        for caret in 0..=text.len() + 2 {
            let found = complete(text, caret, &listed());
            for index in 0..found.items.len() {
                let _ = found.accept(text, index);
            }
        }
    }

    /// A quote that is not closed takes everything after it with it as the text is read, and
    /// none of that is what is being typed.
    #[test]
    fn a_suggestion_in_an_open_quote_keeps_what_is_written_after_the_caret() {
        // `|` is the caret.
        let accepted = |marked: &str| {
            let caret = marked.find('|').unwrap();
            let text = marked.replace('|', "");
            let (text, caret) = complete(&text, caret, &listed()).accept(&text, 0).unwrap();
            format!("{}|{}", &text[..caret], &text[caret..])
        };
        for (typed, expected) in [
            (
                "label:\"nee|ci:failing refresh",
                "label:\"needs review\"| ci:failing refresh",
            ),
            (
                "label:\"nee| ci:failing refresh",
                "label:\"needs review\"| ci:failing refresh",
            ),
            (
                "-label:\"nee|ci:failing refresh",
                "-label:\"needs review\"| ci:failing refresh",
            ),
            (
                "fix label:\"nee| repo:acme/app",
                "fix label:\"needs review\"| repo:acme/app",
            ),
            // The next quote is the start of another term, not the end of this one.
            (
                "label:\"nee|-label:\"a b\" x",
                "label:\"needs review\"| -label:\"a b\" x",
            ),
            (
                "label:\"nee| \"refresh race\"",
                "label:\"needs review\"| \"refresh race\"",
            ),
            // One that is closed is one value, wherever the caret is in it.
            (
                "label:\"nee|ds work\" ci:failing",
                "label:\"needs review\"| ci:failing",
            ),
            ("label:\"nee|\" fix", "label:\"needs review\"| fix"),
            // A filter that was typed right before another one.
            ("ci:f|repo:acme/app", "ci:failing| repo:acme/app"),
            ("ci:f|ail", "ci:failing |"),
            // The caret is before the quote.
            (
                "label:|\"nee ci:failing refresh",
                "label:\"needs review\"| \"nee ci:failing refresh",
            ),
            (
                "-label:n|\"ee ci:failing refresh",
                "-label:\"needs review\"| \"ee ci:failing refresh",
            ),
            (
                "lab|le:\"nee ci:failing refresh",
                "label:|\"nee ci:failing refresh",
            ),
            (
                "ci:f|label:\"nee ci:failing refresh",
                "ci:failing| label:\"nee ci:failing refresh",
            ),
        ] {
            assert_eq!(accepted(typed), expected, "{typed}");
        }
    }

    /// The caret in the name of a filter: that filter is what is being typed, though a part of
    /// its name is the name of another, and an open quote after it stays as it is.
    #[test]
    fn a_suggestion_in_a_name_is_for_the_whole_name() {
        let accepted = |marked: &str| -> Vec<String> {
            let caret = marked.find('|').unwrap();
            let text = marked.replace('|', "");
            let found = complete(&text, caret, &listed());
            (0..found.items.len())
                .map(|index| found.accept(&text, index).unwrap().0)
                .collect()
        };
        for typed in ["la|bel", "-la|bel"] {
            let all = accepted(&format!("{typed}:\"nee ci:failing refresh"));
            for text in &all {
                assert!(text.ends_with(" \"nee ci:failing refresh"), "{text}");
            }
            assert!(!all.is_empty(), "{typed}");
        }
        for typed in [
            "user|-review-requested",
            "user-|review-requested",
            "-user|-review-requested",
            "team|-review-requested",
            "team-|review-requested",
        ] {
            for text in accepted(&format!("{typed}:@me refresh")) {
                assert!(text.matches("review-requested:").count() <= 1, "{text}");
                assert!(text.ends_with(" refresh"), "{text}");
            }
        }
    }

    #[test]
    fn picking_and_taking_out_keep_what_an_open_quote_runs_over() {
        let text = "is:draft label:\"nee ci:failing refresh";
        let written = Written::read(text);
        let picked = written.toggled("repo:acme/app");
        assert_eq!(
            picked,
            "is:draft repo:acme/app label:\"nee ci:failing refresh"
        );
        // What was picked is in force, and can be taken out again.
        assert_eq!(Written::read(&picked).chips().len(), 2);
        assert_eq!(Written::read(&picked).toggled("repo:acme/app"), text);
        assert_eq!(written.without(0), "label:\"nee ci:failing refresh");
        assert_eq!(
            written.with_name("repo"),
            (
                "is:draft repo: label:\"nee ci:failing refresh".to_string(),
                "is:draft repo:".len()
            )
        );
        assert_eq!(
            Written::read("ci:what fix ").with_name("repo"),
            ("ci:what fix repo:".to_string(), 17)
        );
    }

    #[test]
    fn a_mistake_says_what_would_be_right() {
        for (typed, expected) in [
            ("ci:failed", "ci:failing"),
            ("ci:fialing", "ci:failing"),
            ("-ci:running", "-ci:pending"),
            ("checks:failing", "ci:failing"),
            ("status:green", "ci:passing"),
            ("athor:maria", "author:maria"),
            ("repo:app", "repo:acme/app"),
            ("threads:open", "threads:unresolved"),
            ("is:open", "is:ready"),
            ("author:", "author:@me"),
            ("reviewed-by:maria", "reviewed-by:@me"),
            ("size:50", "size:<50"),
            ("size:<=50", "size:<51"),
            ("files:20-5", "files:5..20"),
            ("sort:update-ascending", "sort:updated-asc"),
            ("-sort:size", "sort:size"),
            ("label:\"needs review", "label:\"needs review\""),
            ("fix -label:\"needs review", "fix -label:\"needs review\""),
            ("draft:true", "is:draft"),
            ("draft:false", "is:ready"),
            ("milestone:v2", "\"milestone:v2\""),
            ("x ci:failed y", "x ci:failing y"),
        ] {
            assert_eq!(right(typed).as_deref(), Some(expected), "{typed}");
            assert!(ViewQuery::parse(expected).is_ok(), "{expected}");
        }
        assert_eq!(right("ci:"), None, "any of them could be meant");
        assert_eq!(right("-"), None);
        assert_eq!(
            mistake("ci:failed", &listed()).unwrap().says,
            "\"failed\" is not something ci: knows. It knows passing, failing, pending and none."
        );
        let sentence = |text: &str| mistake(text, &listed()).unwrap().sentence();
        let button = |text: &str| mistake(text, &listed()).unwrap().use_words();
        assert!(sentence("ci:failed").ends_with(" and none. Did you mean ci:failing?"));
        assert_eq!(button("ci:failed").as_deref(), Some("Use ci:failing"));
        assert_eq!(button("ci:"), None);
        assert_eq!(
            button("milestone:v2").as_deref(),
            Some("Look for the words \"milestone:v2\"")
        );
        assert_eq!(
            sentence("milestone:v2"),
            "\"milestone:\" is not a filter GlintDiff knows. To look for these words, write \
             \"milestone:v2\"."
        );
        // The sentence says what the button writes.
        assert_eq!(
            sentence("fix label:\"xyz"),
            "A quoted value is not closed. Did you mean label:\"xyz\"?"
        );
        assert_eq!(
            sentence("\"refresh race"),
            "A quoted value is not closed. To look for these words, write \"refresh race\"."
        );
        assert_eq!(mistake("ci:failing fix", &listed()), None);
    }

    #[test]
    fn a_term_that_can_still_become_right_is_no_mistake_yet() {
        let being_typed = |text: &str| {
            let mistake = mistake(text, &listed()).unwrap();
            is_being_typed(
                &mistake,
                text,
                text.len(),
                &complete(text, text.len(), &listed()),
            )
        };
        assert!(being_typed("ci:"));
        assert!(
            being_typed("base:"),
            "nothing is listed for it, and it is not wrong yet"
        );
        assert!(being_typed("ci:fail"));
        assert!(
            !being_typed("milestone:"),
            "no such filter, whatever follows"
        );
        assert!(!being_typed("ci:xyz"));
        assert!(!being_typed("ci:fail fix"));
        for open in ["\"", "\"refresh ra", "-\"refresh ", "label:\"xyz", "ci:\"x"] {
            assert!(being_typed(open), "{open}: the quote is still open");
        }
        assert!(!being_typed("milestone:\"q4"), "no such filter");
        // The caret has left it.
        let text = "ci:failing \"refresh";
        let wrong = mistake(text, &listed()).unwrap();
        assert!(!is_being_typed(&wrong, text, 10, &Suggestions::default()));
    }

    #[test]
    fn a_term_that_cannot_be_read_leaves_the_others_in_force() {
        let query = |text| Written::read(text).query();
        let of = |text| Some(ViewQuery::parse(text).unwrap());
        assert_eq!(query(""), None);
        assert_eq!(query("ci:"), None);
        assert_eq!(query("repo:acme/app ci:"), of("repo:acme/app"));
        assert_eq!(
            query("-repo:acme/app milestone:v2 fix"),
            of("-repo:acme/app fix")
        );
        assert_eq!(query("ci:failing fix"), of("ci:failing fix"));
    }

    #[test]
    fn chips_say_what_is_set_and_each_can_be_taken_out() {
        let text = "ci:failing -is:draft repo:acme/app label:\"needs review\" refresh \
                    size:50..500 sort:size-asc ci:what";
        let written = Written::read(text);
        let chips = written.chips();
        let words: Vec<&str> = chips.iter().map(|chip| chip.words.as_str()).collect();
        assert_eq!(
            words,
            [
                "Checks failing",
                "Not: Draft",
                "In acme/app",
                "Label needs review",
                "50 to 500 lines",
                "Smallest first",
            ]
        );
        assert_eq!(chips[3].term, "label:\"needs review\"");
        let without = written.without(chips[3].index);
        assert_eq!(
            without,
            "ci:failing -is:draft repo:acme/app refresh size:50..500 sort:size-asc"
        );
        assert_eq!(Written::read("ci:failing").without(0), "");
    }

    #[test]
    fn picking_writes_the_text_and_picking_again_takes_it_out() {
        let pick = |text: &str, term: &str| Written::read(text).toggled(term);
        assert_eq!(pick("", "ci:failing"), "ci:failing");
        assert_eq!(
            pick("ci:failing", "repo:acme/app"),
            "ci:failing repo:acme/app"
        );
        assert_eq!(pick("CI:Failing refresh", "ci:failing"), "refresh");
        // A pull request has one state of its checks, one repository, and is a draft or not.
        assert_eq!(
            pick("ci:failing refresh", "ci:passing"),
            "refresh ci:passing"
        );
        assert_eq!(pick("is:bot is:draft", "is:ready"), "is:bot is:ready");
        // It can have several labels, and what was turned around stays.
        assert_eq!(pick("label:a", "label:b"), "label:a label:b");
        assert_eq!(pick("-ci:failing", "ci:passing"), "-ci:failing ci:passing");
        // What cannot be read makes way: the menu shows the filters that can.
        assert_eq!(pick("ci:", "ci:failing"), "ci:failing");
        assert_eq!(pick("ci:failed fix", "ci:failing"), "fix ci:failing");
        // Two that no pull request has at once: picking settles on one, and does not take out.
        assert_eq!(
            pick("ci:failing ci:passing fix", "ci:failing"),
            "fix ci:failing"
        );
        assert_eq!(pick("ci:failing CI:failing", "ci:failing"), "");
    }

    #[test]
    fn every_choice_of_the_menu_says_how_many_rows_picking_it_leaves() {
        let queue = sample_queue(SampleQueue::Rows);
        let view = ViewQuery::parse("review-requested:@me").unwrap();
        for text in [
            "",
            "ci:failing",
            "repo:acme/app",
            "is:ready ci:passing",
            "label:nothing",
            "ci:",
        ] {
            let Menu {
                groups, left, all, ..
            } = menu(&queue, &view, text);
            assert_eq!(groups.len(), MENU.len());
            let set = Written::read(text).join(|_, _, _| true);
            let set = ViewQuery::parse(&set).unwrap();
            assert_eq!(Some(left.rows), queue.count(&view, Some(&set)), "{text:?}");
            assert_eq!(Some(all), queue.count(&view, None));
            for choice in groups.iter().flat_map(|group| &group.choices) {
                let written = Written::read(text);
                let after = if choice.picked {
                    written.join(|_, _, _| true)
                } else {
                    written.toggled(&choice.term)
                };
                let query = ViewQuery::parse(&after).unwrap();
                assert_eq!(
                    Some(choice.leaves.rows),
                    queue.count(&view, Some(&query)),
                    "{text:?} and {}",
                    choice.term
                );
                assert_eq!(choice.picked, text.contains(&choice.term), "{text:?}");
            }
        }
    }

    /// Whether a second pick takes the place of the first is what the query says: a pull
    /// request has one repository, and any number of labels.
    #[test]
    fn a_group_says_whether_one_or_all_of_its_filters_hold() {
        let queue = sample_queue(SampleQueue::Rows);
        let view = ViewQuery::parse("review-requested:@me").unwrap();
        let menu = menu(&queue, &view, "");
        for group in &menu.groups {
            let [first, second] = &group.choices[..2] else {
                unreachable!()
            };
            let one = Written::read("").toggled(&first.term);
            let both = Written::read(&one).toggled(&second.term);
            if group.one_of {
                assert_eq!(both, second.term, "{}", group.title);
                assert_eq!(group.note(), None);
            } else {
                assert_eq!(both, format!("{} {}", first.term, second.term));
                assert!(group.note().is_some(), "{}", group.title);
            }
        }
        let joint: Vec<&str> = menu
            .groups
            .iter()
            .filter(|group| !group.one_of)
            .map(|group| group.name)
            .collect();
        assert_eq!(joint, ["why", "label", "local"]);
    }

    #[test]
    fn the_menu_says_what_the_filter_leaves_of_the_view() {
        let queue = sample_queue(SampleQueue::Rows);
        let view = ViewQuery::parse("review-requested:@me").unwrap();
        let result = |text: &str| menu(&queue, &view, text).result();
        assert_eq!(result(""), "4 pull requests");
        assert_eq!(result("sort:size"), "4 pull requests");
        assert_eq!(result("repo:acme/app"), "2 of 4 pull requests");
        assert_eq!(result("author:maria"), "1 of 4 pull requests");
        assert_eq!(result("refresh ci:"), "1 of 4 pull requests");
    }

    /// Snoozed rows are not among the ones the view shows, so they are no part of them.
    #[test]
    fn the_result_of_a_filter_for_snoozed_rows_is_not_a_part_of_the_view() {
        let queue = sample_queue(SampleQueue::LocalFirst);
        let view = ViewQuery::parse("review-requested:@me").unwrap();
        let of = |text: &str| menu(&queue, &view, text);
        let snoozed = ViewQuery::parse("is:snoozed").unwrap();
        let count = queue.count(&view, Some(&snoozed)).unwrap();
        assert!(count > 0);
        assert_eq!(of("is:snoozed").result(), pull_requests(count));
        let all = queue.count(&view, None).unwrap();
        assert_eq!(
            of("-is:snoozed").result(),
            format!("{all} of {}", pull_requests(all))
        );
        // A view of snoozed rows has them all.
        assert_eq!(
            menu(&queue, &snoozed, "is:snoozed").result(),
            format!("{count} of {}", pull_requests(count))
        );
    }

    #[test]
    fn two_values_no_pull_request_has_at_once_are_not_shown_as_two_picks() {
        let queue = sample_queue(SampleQueue::Rows);
        let view = ViewQuery::parse("review-requested:@me").unwrap();
        for (text, name, clashes) in [
            ("ci:failing ci:passing", "ci", true),
            ("repo:acme/app repo:acme/nowhere", "repo", true),
            ("ci:failing ci:failing", "ci", false),
            ("ci:failing -ci:passing", "ci", false),
            ("label:bug label:security", "label", false),
        ] {
            let Menu { groups, .. } = menu(&queue, &view, text);
            let group = groups.iter().find(|group| group.name == name).unwrap();
            assert_eq!(group.clash, clashes, "{text}");
            let picked = group.choices.iter().filter(|choice| choice.picked).count();
            assert_eq!(picked == 0, clashes, "{text}");
            if clashes {
                assert_eq!(group.note(), Some("more than one is set"));
                // Each number is what is left once that one is picked.
                let first = &group.choices[0];
                let after = Written::read(text).toggled(&first.term);
                assert_eq!(after, first.term);
                let after = ViewQuery::parse(&after).unwrap();
                assert_eq!(Some(first.leaves.rows), queue.count(&view, Some(&after)));
            }
        }
    }

    #[test]
    fn a_choice_whose_fact_is_not_known_for_every_row_says_so() {
        let queue = sample_queue(SampleQueue::Rows);
        let view = ViewQuery::parse("review-requested:@me").unwrap();
        let Menu { groups, .. } = menu(&queue, &view, "");
        let failing = &groups[0].choices[0];
        assert_eq!(failing.term, "ci:failing");
        assert_eq!(
            (failing.leaves.rows, failing.leaves.unknown),
            (2, 1),
            "one row's checks are not read"
        );
        assert_eq!(failing.leaves.words(), "2, 1 of them not known yet");
        assert_eq!(
            failing.leaves.why_not_known().as_deref(),
            Some(
                "Not read from the host yet: checks. Such rows stay in the list until it is known."
            )
        );
        let repository = groups.iter().find(|group| group.name == "repo").unwrap();
        assert!(repository.choices.iter().all(|c| c.leaves.unknown == 0));
        assert_eq!(repository.choices[0].term, "repo:acme/app");
    }

    #[test]
    fn the_menu_shows_the_most_used_repositories_and_the_one_that_is_picked() {
        let queue = crate::review_queue::sample::sample_queue_of(400);
        let view = ViewQuery::parse("review-requested:@me").unwrap();
        let Menu { groups, .. } = menu(&queue, &view, "");
        for group in &groups {
            assert!(group.choices.len() <= MAX_LISTED_CHOICES, "{}", group.title);
        }
        // Another repository than the listed ones is a choice while it is picked.
        let listed = Listed::of(queue.all_rows());
        if let Some((last, _)) = listed.authors.get(MAX_LISTED_CHOICES) {
            let picked = menu(&queue, &view, &format!("author:{last}"));
            let authors = picked
                .groups
                .iter()
                .find(|group| group.name == "author")
                .unwrap();
            assert!(authors.choices.iter().any(|choice| choice.picked));
        }
    }
}
