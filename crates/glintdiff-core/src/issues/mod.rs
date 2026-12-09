//! The provider-neutral issue model: what an issue is ([`IssueId`]), what state it is in
//! ([`IssueState`] with a [`StateCategory`] every tracker maps onto), what kind of thing it is
//! ([`IssueKind`]), which tracker holds it and what that tracker can tell ([`TrackerDescriptor`],
//! [`IssueCapabilities`]), and the details of one issue as fetched ([`IssueInfo`]).
//!
//! Nothing outside the providers decides anything by a provider's name: a frontend asks the
//! kind, the state category or the tracker's capabilities.

pub mod markdown_tasks;
pub mod state;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub use markdown_tasks::{TaskItem, extract_acceptance_criteria_section, parse_tasks};

/// The tracker an issue lives in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackerKind {
    #[serde(rename = "github")]
    GitHub,
    Jira,
    /// A tracker that is not known, such as a cached row whose provider could not be told.
    #[default]
    #[serde(other)]
    Unknown,
}

impl TrackerKind {
    /// The name stored in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::Jira => "jira",
            Self::Unknown => "unknown",
        }
    }

    /// The kind stored as `name`; `Unknown` for any name this version does not know.
    pub fn parse(name: &str) -> Self {
        match name {
            "github" => Self::GitHub,
            "jira" => Self::Jira,
            _ => Self::Unknown,
        }
    }

    /// The tracker a provider name (as cached before the issue model) belongs to.
    pub fn of_provider(provider: &str) -> Self {
        if provider.starts_with("github") {
            Self::GitHub
        } else if provider.starts_with("jira") || provider.starts_with("atlassian") {
            Self::Jira
        } else {
            Self::Unknown
        }
    }
}

/// What identifies an issue across trackers: the tracker, its host, the scope the key is
/// unique in (`owner/repo`, `group/sub/project`, a Jira project `PROJ`, of any depth) and the
/// key within that scope (`37`, `PROJ-1234`). The text shown for it is
/// [`IssueInfo::display_key`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IssueId {
    pub tracker: TrackerKind,
    pub host: String,
    pub scope: String,
    pub key: String,
}

impl IssueId {
    /// Issue or pull request `number` of the GitHub repository `owner/repo` on `host`.
    pub fn github(host: &str, owner_repo: &str, number: u64) -> Self {
        Self {
            tracker: TrackerKind::GitHub,
            host: host.to_ascii_lowercase(),
            // GitHub names repositories without regard to case; the remote and the
            // addresses GitHub gives may spell one differently.
            scope: owner_repo.to_ascii_lowercase(),
            key: number.to_string(),
        }
    }

    /// The Jira issue `key` (`PROJ-1234`) on `host`; its scope is the project prefix.
    pub fn jira(host: &str, key: &str) -> Self {
        Self {
            tracker: TrackerKind::Jira,
            host: host.to_ascii_lowercase(),
            scope: jira_project(key).to_string(),
            key: key.to_string(),
        }
    }

    /// An issue known only by the text shown for it.
    pub fn unattributed(display_key: &str) -> Self {
        Self {
            tracker: TrackerKind::Unknown,
            host: String::new(),
            scope: String::new(),
            key: display_key.to_string(),
        }
    }

    /// Works out the id of an issue cached before the issue model, from what such a row
    /// holds: the provider's name, the issue's address and its key. `github_host` is the
    /// GitHub host the repository is known to use, for a row whose address does not say.
    /// A row that cannot be attributed gets [`IssueId::unattributed`].
    pub fn from_legacy(provider: &str, url: &str, key: &str, github_host: Option<&str>) -> Self {
        match TrackerKind::of_provider(provider) {
            TrackerKind::GitHub => {
                let number = key.trim_start_matches('#');
                let (host, scope) = match github_url_parts(url) {
                    Some((host, scope)) => (host, scope),
                    None => (
                        github_host.unwrap_or("github.com").to_ascii_lowercase(),
                        String::new(),
                    ),
                };
                Self {
                    tracker: TrackerKind::GitHub,
                    host,
                    scope,
                    key: number.to_string(),
                }
            }
            TrackerKind::Jira => Self::jira(url_host(url).unwrap_or_default(), key),
            TrackerKind::Unknown => Self::unattributed(key),
        }
    }
}

/// The project prefix of a Jira key: `PROJ` of `PROJ-1234`; the whole key when it has none.
fn jira_project(key: &str) -> &str {
    key.rsplit_once('-').map_or(key, |(project, _)| project)
}

/// The host of an `http(s)` address, as written.
pub(crate) fn url_host(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = host.split(':').next()?;
    (!host.is_empty()).then_some(host)
}

/// Host and `owner/repo` of a GitHub issue or pull request address.
fn github_url_parts(url: &str) -> Option<(String, String)> {
    let host = url_host(url)?.to_ascii_lowercase();
    let path = url.split_once("://")?.1.split_once('/')?.1;
    let mut parts = path.split('/');
    let owner = parts.next().filter(|s| !s.is_empty())?;
    let repo = parts.next().filter(|s| !s.is_empty())?;
    matches!(parts.next(), Some("issues" | "pull"))
        .then(|| (host, format!("{owner}/{repo}").to_ascii_lowercase()))
}

/// The category every tracker's states map onto. Decisions (is it finished, should it be
/// shown as closed) are made on this, never on a state's name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateCategory {
    /// Not started: open, to do, new.
    Open,
    /// Work is under way: in progress, in review.
    Started,
    /// Finished as intended: closed as completed, merged, resolved.
    Done,
    /// Finished without being done: not planned, duplicate, closed unmerged.
    Canceled,
    /// Not known, such as an issue cached before states were categorized.
    #[default]
    #[serde(other)]
    Unknown,
}

impl StateCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Started => "started",
            Self::Done => "done",
            Self::Canceled => "canceled",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(name: &str) -> Self {
        match name {
            "open" => Self::Open,
            "started" => Self::Started,
            "done" => Self::Done,
            "canceled" => Self::Canceled,
            _ => Self::Unknown,
        }
    }

    /// Done or canceled.
    pub fn is_closed(self) -> bool {
        matches!(self, Self::Done | Self::Canceled)
    }
}

/// The state of an issue: its category, the tracker's own name for it (`In Review`,
/// `merged`), and why it was closed when the tracker says (`not_planned`, `Duplicate`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueState {
    pub category: StateCategory,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl IssueState {
    /// The state as shown: the tracker's name for it, else its category.
    pub fn label(&self) -> &str {
        if self.name.trim().is_empty() {
            self.category.as_str()
        } else {
            &self.name
        }
    }
}

/// What kind of thing an issue key names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    #[default]
    Issue,
    PullRequest,
    MergeRequest,
    #[serde(other)]
    Other,
}

impl IssueKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Issue => "issue",
            Self::PullRequest => "pull_request",
            Self::MergeRequest => "merge_request",
            Self::Other => "other",
        }
    }

    pub fn parse(name: &str) -> Self {
        match name {
            "issue" => Self::Issue,
            "pull_request" => Self::PullRequest,
            "merge_request" => Self::MergeRequest,
            _ => Self::Other,
        }
    }

    /// The kind of an issue cached before the issue model: on GitHub, the address says
    /// whether a number is a pull request.
    pub fn from_legacy(tracker: TrackerKind, url: &str) -> Self {
        if tracker == TrackerKind::GitHub && url.contains("/pull/") {
            Self::PullRequest
        } else {
            Self::Issue
        }
    }

    /// The kind as a reader says it: "issue", "pull request", "merge request".
    pub fn label(self) -> &'static str {
        match self {
            Self::Issue | Self::Other => "issue",
            Self::PullRequest => "pull request",
            Self::MergeRequest => "merge request",
        }
    }
}

/// What a tracker can tell about an issue. A frontend shows a section only when the tracker
/// has it, instead of asking which tracker it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueCapabilities {
    pub labels: bool,
    pub assignees: bool,
    pub milestone: bool,
    pub comments: bool,
    pub task_lists: bool,
    pub acceptance_criteria: bool,
    pub parent: bool,
    pub sub_issues: bool,
    pub linked_prs: bool,
    pub linked_docs: bool,
    /// Keys can name issues outside the repository or project (`acme/platform#12`).
    pub cross_scope: bool,
    pub search: bool,
}

impl IssueCapabilities {
    pub const GITHUB: Self = Self {
        labels: true,
        assignees: true,
        milestone: true,
        comments: true,
        task_lists: true,
        acceptance_criteria: false,
        parent: true,
        sub_issues: true,
        linked_prs: true,
        linked_docs: false,
        cross_scope: true,
        search: true,
    };

    pub const JIRA: Self = Self {
        labels: true,
        assignees: true,
        milestone: false,
        comments: true,
        task_lists: true,
        acceptance_criteria: true,
        parent: true,
        sub_issues: true,
        linked_prs: false,
        linked_docs: true,
        cross_scope: true,
        search: true,
    };

    pub const NONE: Self = Self {
        labels: false,
        assignees: false,
        milestone: false,
        comments: false,
        task_lists: false,
        acceptance_criteria: false,
        parent: false,
        sub_issues: false,
        linked_prs: false,
        linked_docs: false,
        cross_scope: false,
        search: false,
    };
}

/// Where a tracker comes from: the source control host's own issues (which number issues
/// and pull requests in one sequence), or a tracker of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum TrackerOrigin {
    SourceControl { host: String },
    Standalone,
}

/// A tracker as the frontends present it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackerDescriptor {
    pub kind: TrackerKind,
    pub host: String,
    /// "GitHub", "Jira".
    pub display_name: String,
    /// A short tag for a narrow place: "GH", "JIRA".
    pub badge: String,
    pub origin: TrackerOrigin,
    /// The provider that fetched the issue (`github`, `jira-cloud-rest`, `atlassian-mcp`).
    pub backend: String,
    pub capabilities: IssueCapabilities,
}

impl TrackerDescriptor {
    /// The tracker of `kind` on `host`, fetched through `backend`.
    pub fn new(kind: TrackerKind, host: &str, backend: &str) -> Self {
        let host = host.to_ascii_lowercase();
        let (display_name, badge, origin, capabilities) = match kind {
            TrackerKind::GitHub => (
                "GitHub",
                "GH",
                TrackerOrigin::SourceControl { host: host.clone() },
                IssueCapabilities::GITHUB,
            ),
            TrackerKind::Jira => (
                "Jira",
                "JIRA",
                TrackerOrigin::Standalone,
                IssueCapabilities::JIRA,
            ),
            TrackerKind::Unknown => (
                "Issue tracker",
                "ISSUE",
                TrackerOrigin::Standalone,
                IssueCapabilities::NONE,
            ),
        };
        Self {
            kind,
            host,
            display_name: display_name.to_string(),
            badge: badge.to_string(),
            origin,
            backend: backend.to_string(),
            capabilities,
        }
    }

    /// Whether issue and pull request numbers share one sequence here, so a key alone does
    /// not say which of the two it names.
    pub fn numbers_pull_requests(&self) -> bool {
        matches!(self.origin, TrackerOrigin::SourceControl { .. })
    }
}

/// Another issue or pull request an issue points at (its parent, a sub-issue, a linked pull
/// request).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueLink {
    pub display_key: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<IssueState>,
}

/// How many of an issue's sub-issues are finished.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubIssueProgress {
    pub done: u32,
    pub total: u32,
}

/// One comment of an issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueComment {
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub body_md: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<DateTime<Utc>>,
}

/// Linked Confluence or specification document attached to an issue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedDocument {
    pub title: String,
    pub url: String,
    pub excerpt_md: Option<String>,
}

/// The details of one issue or pull request as a tracker gave them.
///
/// Its JSON is read in the shape this version writes and in the one before the issue model
/// (`key`, `provider`, `status`), and is written with those three as well, so a reader of the
/// old shape still finds them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "wire::IssueInfoWire", into = "wire::IssueInfoWire")]
pub struct IssueInfo {
    pub id: IssueId,
    /// The key as references write it: `#37`, `PROJ-1234`.
    pub display_key: String,
    /// The provider that fetched it (`github`, `jira-cloud-rest`, `atlassian-mcp`).
    pub backend: String,
    pub url: String,
    pub title: String,
    pub state: IssueState,
    pub kind: IssueKind,
    /// The tracker's own name for the kind of issue (`Bug`, `Story`), when it has one.
    pub type_name: Option<String>,
    pub description_md: String,
    pub acceptance_criteria_md: Option<String>,
    pub tasks: Vec<TaskItem>,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub author: Option<String>,
    pub milestone: Option<String>,
    pub parent: Option<IssueLink>,
    pub sub_issues: Vec<IssueLink>,
    pub sub_issue_progress: Option<SubIssueProgress>,
    pub linked_prs: Vec<IssueLink>,
    pub linked_docs: Vec<LinkedDocument>,
    pub comments: Vec<IssueComment>,
    /// How many comments the issue has, when the tracker says; may exceed `comments`.
    pub comment_count: Option<u64>,
    /// Some comments were left out of `comments`.
    pub comment_cut: bool,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub fetched_at: DateTime<Utc>,
}

impl IssueInfo {
    /// An issue with nothing but what identifies it, its address, title and state; every
    /// other detail empty.
    pub fn new(
        id: IssueId,
        display_key: impl Into<String>,
        backend: impl Into<String>,
        url: impl Into<String>,
        title: impl Into<String>,
        state: IssueState,
    ) -> Self {
        Self {
            id,
            display_key: display_key.into(),
            backend: backend.into(),
            url: url.into(),
            title: title.into(),
            state,
            kind: IssueKind::Issue,
            type_name: None,
            description_md: String::new(),
            acceptance_criteria_md: None,
            tasks: Vec::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            author: None,
            milestone: None,
            parent: None,
            sub_issues: Vec::new(),
            sub_issue_progress: None,
            linked_prs: Vec::new(),
            linked_docs: Vec::new(),
            comments: Vec::new(),
            comment_count: None,
            comment_cut: false,
            created_at: None,
            updated_at: None,
            fetched_at: Utc::now(),
        }
    }

    /// Whether this is a pull request rather than an issue.
    pub fn is_pull_request(&self) -> bool {
        self.kind == IssueKind::PullRequest
    }

    /// "issue", "pull request" or "merge request".
    pub fn kind_label(&self) -> &'static str {
        self.kind.label()
    }

    /// The kind to show next to the key, where the key alone does not say it: on a tracker
    /// that numbers issues and pull requests in one sequence. `None` elsewhere.
    pub fn kind_badge(&self) -> Option<&'static str> {
        self.tracker()
            .numbers_pull_requests()
            .then(|| self.kind_label())
    }

    /// The tracker the issue lives in.
    pub fn tracker(&self) -> TrackerDescriptor {
        TrackerDescriptor::new(self.id.tracker, &self.id.host, &self.backend)
    }
}

mod wire {
    //! The JSON shape of [`IssueInfo`]: every field this version knows, plus the three of the
    //! shape before (`key`, `provider`, `status`), which are read when the new ones are
    //! missing and always written.

    use super::*;

    #[derive(Serialize, Deserialize)]
    pub(super) struct IssueInfoWire {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<IssueId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_key: Option<String>,
        #[serde(default)]
        key: String,
        #[serde(default)]
        provider: String,
        #[serde(default)]
        url: String,
        #[serde(default)]
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<IssueState>,
        #[serde(default)]
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<IssueKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        type_name: Option<String>,
        #[serde(default)]
        description_md: String,
        #[serde(default)]
        acceptance_criteria_md: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tasks: Vec<TaskItem>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        labels: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        assignees: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        milestone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<IssueLink>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sub_issues: Vec<IssueLink>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sub_issue_progress: Option<SubIssueProgress>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        linked_prs: Vec<IssueLink>,
        #[serde(default)]
        linked_docs: Vec<LinkedDocument>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        comments: Vec<IssueComment>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comment_count: Option<u64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        comment_cut: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        created_at: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updated_at: Option<DateTime<Utc>>,
        fetched_at: DateTime<Utc>,
    }

    impl From<IssueInfoWire> for IssueInfo {
        fn from(w: IssueInfoWire) -> Self {
            let display_key = w.display_key.unwrap_or(w.key);
            let id = w
                .id
                .unwrap_or_else(|| IssueId::from_legacy(&w.provider, &w.url, &display_key, None));
            let kind = w
                .kind
                .unwrap_or_else(|| IssueKind::from_legacy(id.tracker, &w.url));
            let state = w.state.unwrap_or(IssueState {
                category: StateCategory::Unknown,
                name: w.status,
                reason: None,
            });
            Self {
                id,
                display_key,
                backend: w.provider,
                url: w.url,
                title: w.title,
                state,
                kind,
                type_name: w.type_name,
                description_md: w.description_md,
                acceptance_criteria_md: w.acceptance_criteria_md,
                tasks: w.tasks,
                labels: w.labels,
                assignees: w.assignees,
                author: w.author,
                milestone: w.milestone,
                parent: w.parent,
                sub_issues: w.sub_issues,
                sub_issue_progress: w.sub_issue_progress,
                linked_prs: w.linked_prs,
                linked_docs: w.linked_docs,
                comments: w.comments,
                comment_count: w.comment_count,
                comment_cut: w.comment_cut,
                created_at: w.created_at,
                updated_at: w.updated_at,
                fetched_at: w.fetched_at,
            }
        }
    }

    impl From<IssueInfo> for IssueInfoWire {
        fn from(i: IssueInfo) -> Self {
            Self {
                key: i.display_key.clone(),
                provider: i.backend,
                status: i.state.label().to_string(),
                id: Some(i.id),
                display_key: Some(i.display_key),
                url: i.url,
                title: i.title,
                state: Some(i.state),
                kind: Some(i.kind),
                type_name: i.type_name,
                description_md: i.description_md,
                acceptance_criteria_md: i.acceptance_criteria_md,
                tasks: i.tasks,
                labels: i.labels,
                assignees: i.assignees,
                author: i.author,
                milestone: i.milestone,
                parent: i.parent,
                sub_issues: i.sub_issues,
                sub_issue_progress: i.sub_issue_progress,
                linked_prs: i.linked_prs,
                linked_docs: i.linked_docs,
                comments: i.comments,
                comment_count: i.comment_count,
                comment_cut: i.comment_cut,
                created_at: i.created_at,
                updated_at: i.updated_at,
                fetched_at: i.fetched_at,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_info_json_in_the_shape_before_the_issue_model_still_reads() {
        let github = r##"{
            "key": "#38", "provider": "github",
            "url": "https://github.com/acme/app/pull/38", "title": "Add image preview",
            "status": "merged", "description_md": "", "acceptance_criteria_md": null,
            "linked_docs": [], "fetched_at": "2026-01-02T03:04:05Z"
        }"##;
        let issue: IssueInfo = serde_json::from_str(github).unwrap();
        assert_eq!(issue.display_key, "#38");
        assert_eq!(issue.id, IssueId::github("github.com", "acme/app", 38));
        assert_eq!(issue.kind, IssueKind::PullRequest);
        assert_eq!(issue.state.category, StateCategory::Unknown);
        assert_eq!(issue.state.label(), "merged");
        assert_eq!(issue.backend, "github");
        assert_eq!(issue.kind_badge(), Some("pull request"));

        let jira = r#"{
            "key": "PROJ-1234", "provider": "jira-cloud-rest",
            "url": "https://acme.atlassian.net/browse/PROJ-1234", "title": "Login",
            "status": "In Progress", "description_md": "d",
            "acceptance_criteria_md": "- works", "linked_docs": [],
            "fetched_at": "2026-01-02T03:04:05Z"
        }"#;
        let issue: IssueInfo = serde_json::from_str(jira).unwrap();
        assert_eq!(issue.id, IssueId::jira("acme.atlassian.net", "PROJ-1234"));
        assert_eq!(issue.id.scope, "PROJ");
        assert_eq!(issue.kind, IssueKind::Issue);
        assert_eq!(issue.kind_badge(), None);
        assert_eq!(issue.acceptance_criteria_md.as_deref(), Some("- works"));
    }

    #[test]
    fn issue_info_json_round_trips_and_keeps_the_old_fields_for_old_readers() {
        let mut issue = IssueInfo::new(
            IssueId::jira("jira.example.com", "PROJ-7"),
            "PROJ-7",
            "jira-dc-rest",
            "https://jira.example.com/browse/PROJ-7",
            "Title",
            state::jira_state(Some("indeterminate"), "In Review", None),
        );
        issue.labels = vec!["backend".into()];
        issue.tasks = parse_tasks("- [x] done");
        let json = serde_json::to_value(&issue).unwrap();
        assert_eq!(json["key"], "PROJ-7");
        assert_eq!(json["provider"], "jira-dc-rest");
        assert_eq!(json["status"], "In Review");
        let back: IssueInfo = serde_json::from_value(json).unwrap();
        assert_eq!(back, issue);
    }

    #[test]
    fn legacy_rows_are_attributed_from_what_they_hold() {
        assert_eq!(
            IssueId::from_legacy("github", "", "#5", Some("GIT.corp.example")),
            IssueId {
                tracker: TrackerKind::GitHub,
                host: "git.corp.example".into(),
                scope: String::new(),
                key: "5".into(),
            }
        );
        assert_eq!(
            IssueId::from_legacy(
                "github",
                "https://git.corp.example/acme/platform/issues/5",
                "#5",
                None
            ),
            IssueId::github("git.corp.example", "acme/platform", 5)
        );
        assert_eq!(
            IssueId::from_legacy("atlassian-mcp", "", "PROJ-1", None),
            IssueId {
                tracker: TrackerKind::Jira,
                host: String::new(),
                scope: "PROJ".into(),
                key: "PROJ-1".into(),
            }
        );
        assert_eq!(
            IssueId::from_legacy("linear", "https://linear.app/x", "ENG-1", None),
            IssueId::unattributed("ENG-1")
        );
    }

    #[test]
    fn json_names_are_the_stored_names() {
        for kind in [TrackerKind::GitHub, TrackerKind::Jira, TrackerKind::Unknown] {
            assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str());
            assert_eq!(
                serde_json::from_value::<TrackerKind>(kind.as_str().into()).unwrap(),
                kind
            );
        }
        for category in [
            StateCategory::Open,
            StateCategory::Started,
            StateCategory::Done,
            StateCategory::Canceled,
            StateCategory::Unknown,
        ] {
            assert_eq!(serde_json::to_value(category).unwrap(), category.as_str());
        }
        for kind in [
            IssueKind::Issue,
            IssueKind::PullRequest,
            IssueKind::MergeRequest,
            IssueKind::Other,
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str());
        }
        let github = IssueInfo::new(
            IssueId::github("github.com", "Acme/App", 1),
            "#1",
            "github",
            "",
            "",
            IssueState::default(),
        );
        let json = serde_json::to_value(&github).unwrap();
        assert_eq!(json["id"]["tracker"], "github");
        assert_eq!(json["id"]["scope"], "acme/app");
    }

    #[test]
    fn unknown_names_read_as_unknown() {
        assert_eq!(TrackerKind::parse("gitlab"), TrackerKind::Unknown);
        assert_eq!(StateCategory::parse("triage"), StateCategory::Unknown);
        assert_eq!(IssueKind::parse("epic"), IssueKind::Other);
        let state: IssueState =
            serde_json::from_str(r#"{"category":"blocked","name":"Blocked"}"#).unwrap();
        assert_eq!(state.category, StateCategory::Unknown);
        assert_eq!(state.label(), "Blocked");
    }
}
