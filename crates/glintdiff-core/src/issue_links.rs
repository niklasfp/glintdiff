//! Issue links: which patterns turn a reference into a link in one repository, and where each
//! of them comes from.
//!
//! A pattern ([`Autolink`]) has one of three sources ([`PatternSource`]):
//!
//! - the reviewer made it for this repository: a row of its review database;
//! - the repository's host has it: read by a sync through
//!   [`LinkPatternProvider`](crate::providers::LinkPatternProvider) and kept in the review
//!   database under the repository it was read from ([`HostPatterns`]);
//! - the reviewer made it for all repositories: an entry of `[issue_links]` in `config.toml`
//!   ([`IssueLinksConfig`]).
//!
//! [`IssueLinks::listed`] is the one place that decides which of them counts. For one prefix,
//! ignoring case, that is the repository's own, then the host's, then the one for all
//! repositories. A pattern that fails validation never counts and never stands in the way of
//! another. The apps, the command line and the MCP server take their links from
//! [`IssueLinks::counting`] and show what [`IssueLinks::listed`] says; none of them compares
//! patterns itself.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::autolinks::{self, Autolink};
use crate::comment_time::Clock;
use crate::review_queue::text::clipped_line;

/// `[issue_links]`: the patterns for all repositories, and whether a sync reads the ones the
/// repository's host has.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IssueLinksConfig {
    /// Whether a sync reads the link patterns of the repository's host, and those count. Off,
    /// nothing is asked, and what was read before is kept but does not count.
    pub from_host: bool,
    /// `[[issue_links.patterns]]` entries, kept as written: an entry that cannot be used is
    /// shown with the reason and never makes a link, and does not stop the settings from
    /// loading.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<toml::Value>,
    /// Set where the settings could not be read and these are the defaults in their place
    /// ([`ConfigPaths::load_or_defaults`](crate::config_paths::ConfigPaths::load_or_defaults)):
    /// no host is asked, because that may be switched off there. It is no setting and never
    /// written.
    #[serde(skip)]
    pub unread: bool,
}

impl Default for IssueLinksConfig {
    fn default() -> Self {
        Self {
            from_host: true,
            patterns: Vec::new(),
            unread: false,
        }
    }
}

const PREFIX_KEY: &str = "key_prefix";
const TEMPLATE_KEY: &str = "url_template";
const ALPHANUMERIC_KEY: &str = "is_alphanumeric";

impl IssueLinksConfig {
    pub fn is_default(&self) -> bool {
        self.from_host && self.patterns.is_empty()
    }

    /// Why the host is not asked for its patterns and none of them counts; `None` when it is.
    pub fn host_left_out(&self) -> Option<HostSide> {
        if !self.from_host {
            Some(HostSide::Off)
        } else {
            self.unread.then_some(HostSide::SettingsUnread)
        }
    }

    /// Every entry as a pattern, in the order of the file, with the reason one cannot be used.
    pub fn read(&self) -> Vec<(Autolink, Option<String>)> {
        self.patterns.iter().map(read_entry).collect()
    }

    /// The place of the first entry with this prefix, ignoring case.
    pub fn position(&self, prefix: &str) -> Option<usize> {
        let prefix = prefix.trim();
        // An entry without a prefix is found by its place only.
        if prefix.is_empty() {
            return None;
        }
        self.patterns
            .iter()
            .position(|entry| read_entry(entry).0.key_prefix.eq_ignore_ascii_case(prefix))
    }

    /// Stores `link`, in place of the entry with its prefix when there is one. Further entries
    /// with that prefix, which never counted, go. Keys of the entry that are not a pattern's
    /// stay. The pattern is refused when it is invalid.
    pub fn store(&mut self, link: &Autolink) -> crate::Result<autolinks::Upsert> {
        autolinks::check(link)?;
        let Some(at) = self.position(&link.key_prefix) else {
            self.patterns.push(entry_of(link, None));
            return Ok(autolinks::Upsert::Added);
        };
        let before = self.patterns.clone();
        self.patterns[at] = entry_of(link, Some(&before[at]));
        self.drop_repeats(at, &link.key_prefix);
        Ok(if self.patterns == before {
            autolinks::Upsert::Unchanged
        } else {
            autolinks::Upsert::Updated
        })
    }

    /// Stores `link` in the place of the entry `at`, whatever prefix that has. Another entry
    /// with the prefix of `link` is replaced by it.
    pub fn replace(&mut self, at: usize, link: &Autolink) -> crate::Result<()> {
        if at >= self.patterns.len() {
            return self.store(link).map(|_| ());
        }
        self.set_at(at, link)?;
        self.drop_repeats(at, &link.key_prefix);
        Ok(())
    }

    /// Writes `link` over the entry `at` and leaves every other entry alone.
    pub fn set_at(&mut self, at: usize, link: &Autolink) -> crate::Result<()> {
        autolinks::check(link)?;
        if let Some(entry) = self.patterns.get_mut(at) {
            *entry = entry_of(link, Some(entry));
        }
        Ok(())
    }

    /// Takes the entry with this prefix out, ignoring case, and gives it back. Repeats of it
    /// go too, or one of them would count from now on.
    pub fn remove(&mut self, prefix: &str) -> Option<Autolink> {
        let at = self.position(prefix)?;
        let (link, _) = read_entry(&self.patterns.remove(at));
        while let Some(at) = self.position(prefix) {
            self.patterns.remove(at);
        }
        Some(link)
    }

    /// Stores `links`, merged by prefix; with `replace`, every other entry goes. All of them are
    /// checked first, and one that is invalid stops the import before anything changes.
    pub fn import(
        &mut self,
        links: &[Autolink],
        replace: bool,
    ) -> crate::Result<autolinks::ImportStats> {
        for link in links {
            autolinks::check(link)?;
        }
        let mut stats = autolinks::ImportStats::default();
        for link in links {
            match self.store(link)? {
                autolinks::Upsert::Added => stats.added += 1,
                autolinks::Upsert::Updated => stats.updated += 1,
                autolinks::Upsert::Unchanged => stats.unchanged += 1,
            }
        }
        if replace {
            let before = self.patterns.len();
            self.patterns.retain(|entry| {
                let (stored, _) = read_entry(entry);
                let same =
                    |link: &Autolink| link.key_prefix.eq_ignore_ascii_case(&stored.key_prefix);
                links.iter().any(same)
            });
            stats.removed = before - self.patterns.len();
        }
        Ok(stats)
    }

    /// Takes the entry at this place out, and only that one.
    pub fn remove_at(&mut self, at: usize) -> Option<Autolink> {
        (at < self.patterns.len()).then(|| read_entry(&self.patterns.remove(at)).0)
    }

    fn drop_repeats(&mut self, keep: usize, prefix: &str) {
        let mut at = 0;
        self.patterns.retain(|entry| {
            let own = at == keep;
            at += 1;
            own || !read_entry(entry).0.key_prefix.eq_ignore_ascii_case(prefix)
        });
    }
}

/// An entry of `[[issue_links.patterns]]` as a pattern, with what is missing left empty, and
/// why it cannot be used.
fn read_entry(entry: &toml::Value) -> (Autolink, Option<String>) {
    let text = |key: &str| entry.get(key).and_then(toml::Value::as_str);
    let alphanumeric = entry.get(ALPHANUMERIC_KEY);
    let link = Autolink {
        key_prefix: text(PREFIX_KEY).unwrap_or_default().to_string(),
        url_template: text(TEMPLATE_KEY).unwrap_or_default().to_string(),
        // Absent it is `true`, as in the JSON GitHub gives and `glintdiff autolink` reads.
        is_alphanumeric: alphanumeric.and_then(toml::Value::as_bool).unwrap_or(true),
    };
    let missing = |key: &str| match entry.get(key) {
        None => Some(format!("it has no {key}")),
        Some(value) if value.as_str().is_none() => Some(format!("its {key} is not a text")),
        Some(_) => None,
    };
    let problem = if entry.as_table().is_none() {
        Some(format!(
            "it is not a table with {PREFIX_KEY} and {TEMPLATE_KEY}"
        ))
    } else {
        missing(PREFIX_KEY)
            .or_else(|| missing(TEMPLATE_KEY))
            .or_else(|| {
                alphanumeric
                    .is_some_and(|value| value.as_bool().is_none())
                    .then(|| format!("its {ALPHANUMERIC_KEY} is not true or false"))
            })
            .or_else(|| autolinks::problem(&link))
    };
    (link, problem)
}

/// `link` as an entry, written over `entry` where it takes the place of one.
fn entry_of(link: &Autolink, entry: Option<&toml::Value>) -> toml::Value {
    let mut table = entry
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_default();
    table.insert(PREFIX_KEY.into(), link.key_prefix.clone().into());
    table.insert(TEMPLATE_KEY.into(), link.url_template.clone().into());
    table.insert(ALPHANUMERIC_KEY.into(), link.is_alphanumeric.into());
    toml::Value::Table(table)
}

/// Where a pattern comes from, in the order they count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatternSource {
    /// Made by the reviewer for one repository.
    Repository,
    /// Set up for the repository on its host.
    Host,
    /// Made by the reviewer for all repositories.
    AllRepositories,
}

/// The patterns of a JSON list that belong to `source`, and how many others it holds. A list of
/// `glintdiff autolink list --json` has the patterns of every source and says of each where it
/// is from (`source`); taken as a whole, the host's and the ones for all repositories would
/// become the repository's own. A pattern that does not say it, as GitHub's do not, is taken.
pub fn parse_list(text: &str, source: PatternSource) -> crate::Result<(Vec<Autolink>, usize)> {
    #[derive(Deserialize)]
    struct Origin {
        #[serde(default)]
        source: serde_json::Value,
    }
    let links = autolinks::parse_github_json(text)?;
    let origins: Vec<Origin> = serde_json::from_str(text)
        .map_err(|e| crate::CoreError::Provider(format!("not a JSON array of autolinks: {e}")))?;
    let of_source = |origin: &Origin| {
        PatternSource::deserialize(&origin.source).map_or(true, |stated| stated == source)
    };
    let all = links.len();
    let links: Vec<Autolink> = links
        .into_iter()
        .zip(&origins)
        .filter(|(_, origin)| of_source(origin))
        .map(|(link, _)| link)
        .collect();
    let others = all - links.len();
    Ok((links, others))
}

/// The most patterns of one host that are kept: more than any host lets a repository have.
pub const MAX_HOST_PATTERNS: usize = 1000;

/// A repository as its remote names it, which the patterns read from its host are kept under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostedRepository {
    pub host: String,
    /// `owner/repo`.
    pub path: String,
}

/// What the host said about the link patterns of a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkPatterns {
    /// What it has, unchecked. `cut` says that there are more than were read.
    Read { links: Vec<Autolink>, cut: bool },
    /// It does not show them to this account, or not this way: the reason, as a sentence. This
    /// is an answer and no failure.
    NotShown(String),
}

/// What a sync read of the link patterns the host has for one repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostPatterns {
    /// The host as a reader knows it, "GitHub", as its provider says.
    pub host_name: String,
    /// The repository there, `acme/app`.
    pub repository: String,
    /// What was read last, valid or not: a row changed by hand is listed with its problem.
    pub links: Vec<Autolink>,
    /// How many the host gave that cannot be used. They were not stored.
    pub left_out: usize,
    /// When `links` was read; `None` when the host never showed them.
    pub read_at: Option<DateTime<Utc>>,
    /// Whether the host has more than are kept ([`MAX_HOST_PATTERNS`]).
    pub cut: bool,
    /// Why the host did not show them the last time it answered, as a sentence.
    pub not_shown: Option<String>,
    /// Why the last sync got no answer from the host; `None` once one did.
    pub not_read: Option<NotRead>,
}

/// A sync that did not come to read the link patterns of the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotRead {
    /// What stood in the way, as a sentence.
    pub why: String,
    pub at: DateTime<Utc>,
}

impl NotRead {
    /// `why` is an error's message, which can hold a host's own words: it is made one line of a
    /// bounded length.
    pub fn new(why: &str, at: DateTime<Utc>) -> Self {
        const MAX_WHY_CHARS: usize = 300;
        let mut why = clipped_line(why, MAX_WHY_CHARS);
        if !why.ends_with(['.', '!', '?', '…']) {
            why.push('.');
        }
        Self { why, at }
    }
}

/// Where the patterns of the host stand.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum HostSide {
    /// The setting is off.
    Off,
    /// The settings could not be read, and it may be off there.
    SettingsUnread,
    /// The repository has no remote, so there is no host.
    #[default]
    NoHost,
    /// The remote is on a host GlintDiff reads no patterns from.
    NotOffered {
        host: String,
    },
    /// No sync has asked yet.
    NotAsked,
    Read(HostPatterns),
}

impl HostSide {
    fn links(&self) -> &[Autolink] {
        match self {
            Self::Read(read) => &read.links,
            _ => &[],
        }
    }

    /// The host as a reader knows it, where something was read from it.
    pub fn host_name(&self) -> &str {
        match self {
            Self::Read(read) => &read.host_name,
            _ => "the host",
        }
    }

    /// What there is to say about the patterns of the host: when they were read, or why there
    /// are none. One or two sentences.
    pub fn status(&self, clock: &Clock) -> String {
        let read = match self {
            Self::Off => {
                return "Patterns from the repository's host are switched off: a sync does not \
                        ask for them, and none counts."
                    .to_string();
            }
            Self::SettingsUnread => {
                return "The host is not asked for its patterns, and none counts, because the \
                        settings could not be read."
                    .to_string();
            }
            Self::NoHost => {
                return "This repository has no remote, so there is no host to read patterns \
                        from."
                    .to_string();
            }
            Self::NotOffered { host } => {
                return format!("GlintDiff does not read link patterns from {host}.");
            }
            Self::NotAsked => {
                return "The host has not been asked yet: the next sync reads its patterns."
                    .to_string();
            }
            Self::Read(read) => read,
        };
        let HostPatterns {
            host_name,
            repository,
            links,
            left_out,
            read_at,
            cut,
            not_shown,
            not_read,
        } = read;
        if let Some(NotRead { why, at }) = not_read {
            let mut said = format!(
                "The last sync, {}, could not read the patterns {repository} has on \
                 {host_name}: {why}",
                clock.ago(*at)
            );
            if let Some(at) = read_at.filter(|_| !links.is_empty()) {
                said.push_str(&format!(" The ones here were read {}.", clock.ago(at)));
            }
            return said;
        }
        let mut said = match (not_shown, read_at) {
            (Some(why), Some(at)) if !links.is_empty() => {
                format!("{why} The ones here were read {}.", clock.ago(*at))
            }
            (Some(why), _) => why.clone(),
            (None, Some(at)) if links.is_empty() && *left_out == 0 => format!(
                "{host_name} has no link patterns for {repository}. It was asked {}.",
                clock.ago(*at)
            ),
            (None, Some(at)) => format!(
                "Read from {repository} on {host_name} {}. The next sync brings them up to date.",
                clock.ago(*at)
            ),
            (None, None) => format!("{host_name} has not said which patterns {repository} has."),
        };
        if *cut {
            said.push_str(&format!(
                " It has more than GlintDiff keeps: the list was cut to {}.",
                links.len()
            ));
        }
        match left_out {
            0 => {}
            1 => said.push_str(" 1 more cannot be used and was left out."),
            n => said.push_str(&format!(" {n} more cannot be used and were left out.")),
        }
        said
    }
}

/// Whether a listed pattern makes links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Counts,
    /// It fails validation, for this reason.
    Invalid(String),
    /// A pattern of this source has the same prefix and counts instead.
    Unused(PatternSource),
}

/// One pattern of one source, and whether it counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedPattern {
    pub source: PatternSource,
    /// Its place among the patterns of its source.
    pub index: usize,
    pub link: Autolink,
    pub standing: Standing,
}

impl ListedPattern {
    pub fn counts(&self) -> bool {
        self.standing == Standing::Counts
    }

    /// Why the pattern makes no link, as a sentence; `None` for one that counts. `host` is
    /// [`HostSide::host_name`].
    pub fn why_not(&self, host: &str) -> Option<String> {
        let because = match &self.standing {
            Standing::Counts => return None,
            Standing::Invalid(problem) => return Some(format!("Ignored: {problem}.")),
            Standing::Unused(source) if *source == self.source => {
                return Some("Not used: another one above it has the same prefix.".to_string());
            }
            Standing::Unused(PatternSource::Repository) => {
                "this repository has a pattern of its own with this prefix".to_string()
            }
            Standing::Unused(PatternSource::Host) => {
                format!("{host} has a pattern with this prefix for this repository")
            }
            Standing::Unused(PatternSource::AllRepositories) => {
                "one for all repositories has the same prefix".to_string()
            }
        };
        Some(format!("Not used here: {because}."))
    }
}

/// Every pattern there is for one repository, by its source.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IssueLinks {
    /// The patterns made for the repository, as its review database has them.
    pub repository: Vec<Autolink>,
    pub host: HostSide,
    pub all: IssueLinksConfig,
}

impl IssueLinks {
    /// Every pattern in the order the sources count, and within one source in its own order,
    /// with whether it counts.
    pub fn listed(&self) -> Vec<ListedPattern> {
        let with_problem = |link: &Autolink| (link.clone(), autolinks::problem(link));
        let host: &[Autolink] = match self.all.host_left_out() {
            None => self.host.links(),
            Some(_) => &[],
        };
        let sources = [
            (
                PatternSource::Repository,
                self.repository.iter().map(with_problem).collect(),
            ),
            (PatternSource::Host, host.iter().map(with_problem).collect()),
            (PatternSource::AllRepositories, self.all.read()),
        ];
        let mut taken: HashMap<String, PatternSource> = HashMap::new();
        let mut out = Vec::new();
        for (source, links) in sources {
            let links: Vec<(Autolink, Option<String>)> = links;
            for (index, (link, problem)) in links.into_iter().enumerate() {
                let prefix = link.key_prefix.to_ascii_lowercase();
                let standing = match (problem, taken.get(&prefix)) {
                    (Some(problem), _) => Standing::Invalid(problem),
                    (None, Some(first)) => Standing::Unused(*first),
                    (None, None) => {
                        taken.insert(prefix, source);
                        Standing::Counts
                    }
                };
                out.push(ListedPattern {
                    source,
                    index,
                    link,
                    standing,
                });
            }
        }
        out
    }

    /// The patterns that make links.
    pub fn counting(&self) -> Vec<ListedPattern> {
        let mut listed = self.listed();
        listed.retain(ListedPattern::counts);
        listed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autolinks::{Upsert, link};
    use PatternSource::{AllRepositories, Host, Repository};

    fn entry(text: &str) -> toml::Value {
        toml::Value::Table(toml::from_str(text).unwrap())
    }

    fn all(links: &[Autolink]) -> IssueLinksConfig {
        IssueLinksConfig {
            patterns: links.iter().map(|l| entry_of(l, None)).collect(),
            ..IssueLinksConfig::default()
        }
    }

    fn read(links: &[Autolink]) -> HostSide {
        HostSide::Read(HostPatterns {
            host_name: "GitHub".to_string(),
            repository: "acme/app".to_string(),
            links: links.to_vec(),
            read_at: Some(Utc::now()),
            ..HostPatterns::default()
        })
    }

    fn at(host: &str) -> String {
        format!("https://{host}.example/<num>")
    }

    fn standings(links: &IssueLinks) -> Vec<(PatternSource, String, Standing)> {
        links
            .listed()
            .into_iter()
            .map(|p| (p.source, p.link.key_prefix, p.standing))
            .collect()
    }

    fn counting(links: &IssueLinks) -> Vec<Autolink> {
        let counting = links.counting().into_iter();
        counting.map(|pattern| pattern.link).collect()
    }

    #[test]
    fn one_prefix_counts_for_the_repository_then_the_host_then_all_repositories() {
        let own = link("PROJ-", &at("own"), false);
        let host = link("proj-", &at("host"), true);
        let everywhere = link("Proj-", &at("all"), false);
        let mut links = IssueLinks {
            repository: vec![own.clone()],
            host: read(std::slice::from_ref(&host)),
            all: all(std::slice::from_ref(&everywhere)),
        };
        assert_eq!(counting(&links), [own]);
        assert_eq!(
            standings(&links),
            [
                (Repository, "PROJ-".into(), Standing::Counts),
                (Host, "proj-".into(), Standing::Unused(Repository)),
                (
                    AllRepositories,
                    "Proj-".into(),
                    Standing::Unused(Repository)
                ),
            ]
        );
        links.repository.clear();
        assert_eq!(counting(&links), [host]);
        assert_eq!(
            links.listed()[1].why_not("GitHub").as_deref(),
            Some("Not used here: GitHub has a pattern with this prefix for this repository.")
        );
        links.host = read(&[]);
        assert_eq!(counting(&links), [everywhere]);
    }

    #[test]
    fn other_prefixes_of_every_source_count_together() {
        let links = IssueLinks {
            repository: vec![link("OWN-", &at("own"), false)],
            host: read(&[link("HOST-", &at("host"), false)]),
            all: all(&[link("ALL-", &at("all"), false)]),
        };
        let prefixes: Vec<_> = counting(&links).into_iter().map(|l| l.key_prefix).collect();
        assert_eq!(prefixes, ["OWN-", "HOST-", "ALL-"]);
    }

    #[test]
    fn an_invalid_pattern_makes_no_link_and_hides_none() {
        let links = IssueLinks {
            repository: vec![link("PROJ-", "ftp://own.example/<num>", false)],
            host: read(&[link("PROJ-", "javascript:alert(<num>)", false)]),
            all: all(&[link("PROJ-", &at("all"), false)]),
        };
        assert_eq!(counting(&links), [link("PROJ-", &at("all"), false)]);
        let listed = links.listed();
        assert!(matches!(listed[0].standing, Standing::Invalid(_)));
        assert!(matches!(listed[1].standing, Standing::Invalid(_)));
        let why = listed[0].why_not("GitHub").unwrap();
        assert!(why.starts_with("Ignored: the URL template"), "{why}");
    }

    #[test]
    fn a_repeated_prefix_in_one_source_counts_once() {
        let links = IssueLinks {
            all: all(&[link("A-", &at("one"), false), link("a-", &at("two"), false)]),
            ..IssueLinks::default()
        };
        assert_eq!(counting(&links), [link("A-", &at("one"), false)]);
        assert_eq!(
            links.listed()[1].why_not("").as_deref(),
            Some("Not used: another one above it has the same prefix.")
        );
    }

    #[test]
    fn switched_off_the_patterns_of_the_host_neither_count_nor_show() {
        let mut links = IssueLinks {
            host: read(&[link("PROJ-", &at("host"), false)]),
            all: all(&[link("PROJ-", &at("all"), false)]),
            ..IssueLinks::default()
        };
        links.all.from_host = false;
        assert_eq!(counting(&links), [link("PROJ-", &at("all"), false)]);
        assert_eq!(links.listed().len(), 1);
    }

    #[test]
    fn an_entry_that_cannot_be_used_is_read_with_its_reason() {
        let config = IssueLinksConfig {
            patterns: vec![
                entry("url_template = \"https://x.example/<num>\""),
                entry("key_prefix = 7\nurl_template = \"https://x.example/<num>\""),
                entry("key_prefix = \"A-\"\nurl_template = \"https://x.example\""),
                entry(
                    "key_prefix = \"B-\"\nurl_template = \"https://x.example/<num>\"\n\
                     is_alphanumeric = \"yes\"",
                ),
                toml::Value::String("PROJ-".into()),
                entry("key_prefix = \"C-\"\nurl_template = \"https://x.example/<num>\""),
            ],
            ..IssueLinksConfig::default()
        };
        let problems: Vec<_> = config.read().into_iter().map(|(_, p)| p).collect();
        assert_eq!(problems[0].as_deref(), Some("it has no key_prefix"));
        assert_eq!(problems[1].as_deref(), Some("its key_prefix is not a text"));
        assert!(problems[2].as_deref().unwrap().contains("<num>"));
        assert!(problems[3].as_deref().unwrap().contains("true or false"));
        assert!(problems[4].as_deref().unwrap().contains("not a table"));
        assert_eq!(problems[5], None);
        assert!(config.read()[5].0.is_alphanumeric);
        let links = IssueLinks {
            all: config,
            ..IssueLinks::default()
        };
        assert_eq!(counting(&links).len(), 1);
    }

    #[test]
    fn storing_keeps_the_place_and_the_unknown_keys_of_an_entry() {
        let mut config = IssueLinksConfig {
            patterns: vec![
                entry(
                    "key_prefix = \"A-\"\nurl_template = \"https://x.example/<num>\"\nnote = \"mine\"",
                ),
                entry("key_prefix = \"B-\"\nurl_template = \"https://x.example/<num>\""),
                entry("key_prefix = \"a-\"\nurl_template = \"https://y.example/<num>\""),
            ],
            ..IssueLinksConfig::default()
        };
        let new = link("a-", &at("new"), false);
        assert_eq!(config.store(&new).unwrap(), Upsert::Updated);
        assert_eq!(config.store(&new).unwrap(), Upsert::Unchanged);
        assert_eq!(config.patterns.len(), 2);
        assert_eq!(config.read()[0].0, new);
        assert_eq!(config.patterns[0]["note"].as_str(), Some("mine"));
        assert_eq!(
            config.store(&link("C-", &at("c"), true)).unwrap(),
            Upsert::Added
        );
        assert!(config.store(&link("D-", "ftp://x/<num>", true)).is_err());
        // An edit that takes the prefix of another entry replaces that one.
        config.replace(0, &link("B-", &at("new"), false)).unwrap();
        let prefixes: Vec<_> = config
            .read()
            .into_iter()
            .map(|(l, _)| l.key_prefix)
            .collect();
        assert_eq!(prefixes, ["B-", "C-"]);
        assert_eq!(config.patterns[0]["note"].as_str(), Some("mine"));
        assert_eq!(config.remove("b-").unwrap().key_prefix, "B-");
        assert_eq!(config.remove("b-"), None);
        assert_eq!(config.patterns.len(), 1);
    }

    #[test]
    fn the_status_says_when_the_host_was_read_or_why_there_is_nothing() {
        let clock = Clock::System;
        let mut patterns = HostPatterns {
            host_name: "GitHub".into(),
            repository: "acme/app".into(),
            not_shown: Some("GitHub shows them to an admin of acme/app only.".into()),
            ..HostPatterns::default()
        };
        let says = |p: &HostPatterns| HostSide::Read(p.clone()).status(&clock);
        assert_eq!(
            says(&patterns),
            "GitHub shows them to an admin of acme/app only."
        );
        patterns.links = vec![link("A-", &at("a"), false)];
        patterns.read_at = Some(Utc::now() - chrono::Duration::days(2));
        assert!(
            says(&patterns).contains("The ones here were read 2 days ago."),
            "{}",
            says(&patterns)
        );
        patterns.not_shown = None;
        patterns.left_out = 2;
        assert!(says(&patterns).ends_with("2 more cannot be used and were left out."));
        patterns.links.clear();
        patterns.left_out = 0;
        assert!(says(&patterns).starts_with("GitHub has no link patterns for acme/app."));

        // Not all of them were read, which says nothing against the ones that were not.
        patterns.links = vec![link("A-", &at("a"), false)];
        patterns.cut = true;
        assert!(says(&patterns).ends_with("the list was cut to 1."));
        assert!(!says(&patterns).contains("cannot be used"));

        // The last sync got no answer: that is said first, and what was read before is there.
        patterns.not_read = Some(NotRead {
            why: "GitHub did not answer.".into(),
            at: Utc::now() - chrono::Duration::hours(3),
        });
        assert_eq!(
            says(&patterns),
            "The last sync, 3 hours ago, could not read the patterns acme/app has on GitHub: \
             GitHub did not answer. The ones here were read 2 days ago."
        );
        patterns.links.clear();
        patterns.read_at = None;
        assert!(says(&patterns).ends_with("GitHub did not answer."));
        for side in [
            HostSide::Off,
            HostSide::NoHost,
            HostSide::NotAsked,
            HostSide::NotOffered {
                host: "git.example.com".into(),
            },
        ] {
            assert!(!side.status(&clock).is_empty());
        }
    }
}
