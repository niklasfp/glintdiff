//! The Review Queue's network-free core: the row model, the query language with its
//! three-valued evaluator and planner, the built-in views, and the words both apps show.
//!
//! The model, the query language and the words touch neither the network, the file system nor
//! a frontend. A host fills a [`QueueItem`] in, local review state fills a [`LocalFacts`], and
//! the two make a [`QueueRow`]. A fact that has not been fetched is [`Known::Unknown`], and a
//! query over it is [`query::Tri::Unknown`] rather than a silent hide.
//!
//! Between the provider and the apps: [`run::ReviewQueueRun`] fetches on a thread of its own
//! and streams [`run::QueueEvent`]s, [`local`] joins listed rows with the local clones'
//! review databases (read-only), [`ReviewQueue`] is the state both apps draw from,
//! `snapshot.rs` keeps its listings in the state directory between runs, and [`snooze`] keeps
//! the pull requests the reviewer snoozed, on this machine only.

pub mod detail;
pub mod filters;
pub mod local;
pub mod provider;
pub mod query;
pub mod run;
/// The queue the headless scenes and tests of both apps draw.
#[doc(hidden)]
pub mod sample;
mod snapshot;
pub mod snooze;
mod state;
pub mod text;
pub mod view_settings;
mod views;

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub use snooze::{Snooze, SnoozeChanges, SnoozeEnd, SnoozeUntil, Snoozes};
pub use state::{AccountStatus, ReviewQueue, VisibleRow};
pub use views::{QueueView, builtin_views};

use crate::providers::ReviewState;
use crate::pull_request::{PullRequestRef, PullRequestRepo};

/// Names one pull request across hosts and repositories.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct QueueItemKey {
    pub host: String,
    /// `owner/repo` today; the full path once hosts other than GitHub are supported.
    pub repo_path: String,
    pub number: u64,
}

impl QueueItemKey {
    /// The reference the existing pull request flow opens.
    pub fn reference(&self) -> PullRequestRef {
        let (owner, repo) = self
            .repo_path
            .split_once('/')
            .unwrap_or((self.repo_path.as_str(), ""));
        PullRequestRef {
            repo: Some(PullRequestRepo {
                host: Some(self.host.clone()),
                owner: owner.to_string(),
                repo: repo.to_string(),
            }),
            number: self.number,
        }
    }

    /// `acme/app #412`, the way a row names itself.
    pub fn label(&self) -> String {
        format!("{} #{}", self.repo_path, self.number)
    }
}

/// A fact that is either known or has not been fetched, or could not be.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Known<T> {
    Unknown,
    Known(T),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueAuthor {
    pub login: String,
    pub is_bot: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffSize {
    pub additions: u32,
    pub deletions: u32,
    pub changed_files: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

/// A request for a person or for a team. A team is written `org/slug`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reviewer {
    User(String),
    Team(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestedReviewer {
    pub who: Reviewer,
    pub code_owner: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Involvement {
    pub review_requested: bool,
    pub reviewed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MyReview {
    pub state: ReviewState,
    pub submitted_at: DateTime<Utc>,
    pub commit_oid: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CiRollup {
    Passing,
    Failing,
    Pending,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadCount {
    pub unresolved: u32,
    pub total: u32,
}

/// One open pull request as the queue lists it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueueItem {
    pub key: QueueItemKey,
    /// The host's opaque id, used to enrich the row.
    pub node_id: String,
    pub url: String,
    pub title: String,
    pub author: QueueAuthor,
    pub is_draft: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub base_ref: String,
    pub head_oid: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub size: Option<DiffSize>,
    pub review_decision: Option<ReviewDecision>,
    pub requested: Vec<RequestedReviewer>,
    pub involvement: Involvement,
    pub my_review: Option<MyReview>,
    pub threads: Known<ThreadCount>,
    pub ci: Known<CiRollup>,
}

/// What the local checkout and review store know about a listed pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalFacts {
    pub clone: Option<PathBuf>,
    pub remote: Option<String>,
    /// The Git directory the clone shares with its worktrees, with links resolved: whether two
    /// working trees are of one repository.
    pub repository: Option<PathBuf>,
    /// Files with a `Reviewed` mark, as [`ReviewGlance::reviewed_files`] counts them.
    ///
    /// [`ReviewGlance::reviewed_files`]: crate::store::ReviewGlance::reviewed_files
    pub reviewed_files: u64,
    pub flagged_files: u64,
    pub open_comments: u64,
    pub unpublished_comments: u64,
    pub last_opened_head: Option<String>,
}

/// A listed pull request together with what is known about it locally.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueueRow {
    pub item: QueueItem,
    pub local: Known<LocalFacts>,
}

/// Whether the pull request moved on since its review was last opened here: its head on the
/// host is not the head the local review session was last opened at. `None` while either is
/// unknown: the row has no local session (never opened here, not cloned, or not looked up
/// yet), or the host did not say its head. `local:changed` and [`text::local_line`] both ask
/// this, so the filter and the words cannot disagree.
pub fn changed_since_opened(row: &QueueRow) -> Option<bool> {
    let Known::Known(local) = &row.local else {
        return None;
    };
    let opened = local
        .last_opened_head
        .as_deref()
        .filter(|oid| !oid.is_empty())?;
    let head = row.item.head_oid.as_str();
    if head.is_empty() {
        return None;
    }
    Some(!opened.eq_ignore_ascii_case(head))
}

/// How the viewer is on a pull request, worked out once for the `why:` qualifiers and
/// [`text::why_text`] so the filter and the words cannot disagree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewerInvolvement {
    /// A `User(viewer)` request is present.
    pub directly_requested: bool,
    /// A review is requested of the viewer, but not directly: through a team.
    pub team_requested: bool,
    /// The viewer's own request is flagged `code_owner`: the `User(viewer)` request, or, when
    /// the request came through a team, any team request.
    pub code_owner: bool,
}

/// Works out [`ViewerInvolvement`] for `viewer`. Only the viewer's own requests count.
pub fn viewer_involvement(item: &QueueItem, viewer: &str) -> ViewerInvolvement {
    let is_viewer = |reviewer: &Reviewer| matches!(reviewer, Reviewer::User(login) if login.eq_ignore_ascii_case(viewer));
    let directly_requested = item.requested.iter().any(|request| is_viewer(&request.who));
    let team_requested = item.involvement.review_requested && !directly_requested;
    let code_owner = if directly_requested {
        item.requested
            .iter()
            .any(|request| is_viewer(&request.who) && request.code_owner)
    } else if team_requested {
        item.requested
            .iter()
            .any(|request| matches!(request.who, Reviewer::Team(_)) && request.code_owner)
    } else {
        false
    };
    ViewerInvolvement {
        directly_requested,
        team_requested,
        code_owner,
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::*;

    fn sample_row() -> QueueRow {
        let at = Utc.with_ymd_and_hms(2026, 12, 8, 9, 30, 0).unwrap();
        QueueRow {
            item: QueueItem {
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
                labels: vec!["needs review".to_string()],
                assignees: vec!["acme-reviewer".to_string()],
                size: Some(DiffSize {
                    additions: 182,
                    deletions: 40,
                    changed_files: 6,
                }),
                review_decision: Some(ReviewDecision::ReviewRequired),
                requested: vec![
                    RequestedReviewer {
                        who: Reviewer::User("acme-reviewer".to_string()),
                        code_owner: false,
                    },
                    RequestedReviewer {
                        who: Reviewer::Team("acme/platform".to_string()),
                        code_owner: true,
                    },
                ],
                involvement: Involvement {
                    review_requested: true,
                    reviewed: false,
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
            },
            local: Known::Known(LocalFacts {
                clone: Some(PathBuf::from("/repos/app")),
                remote: Some("origin".to_string()),
                repository: None,
                reviewed_files: 3,
                flagged_files: 1,
                open_comments: 2,
                unpublished_comments: 2,
                last_opened_head: Some("abc123".to_string()),
            }),
        }
    }

    #[test]
    fn model_types_serde_round_trip() {
        let row = sample_row();
        let json = serde_json::to_string(&row).unwrap();
        let back: QueueRow = serde_json::from_str(&json).unwrap();
        assert_eq!(back, row);

        let key = row.item.key.clone();
        let json = serde_json::to_string(&key).unwrap();
        assert_eq!(serde_json::from_str::<QueueItemKey>(&json).unwrap(), key);

        let facts = LocalFacts {
            clone: None,
            remote: None,
            repository: None,
            reviewed_files: 0,
            flagged_files: 0,
            open_comments: 0,
            unpublished_comments: 0,
            last_opened_head: None,
        };
        let json = serde_json::to_string(&facts).unwrap();
        assert_eq!(serde_json::from_str::<LocalFacts>(&json).unwrap(), facts);

        let unknown = QueueRow {
            item: row.item,
            local: Known::Unknown,
        };
        let json = serde_json::to_string(&unknown).unwrap();
        assert_eq!(serde_json::from_str::<QueueRow>(&json).unwrap(), unknown);
    }

    #[test]
    fn key_converts_to_a_pull_request_reference() {
        let key = QueueItemKey {
            host: "github.com".to_string(),
            repo_path: "acme/app".to_string(),
            number: 412,
        };
        let reference = key.reference();
        let repo = reference.repo.unwrap();
        assert_eq!(repo.host.as_deref(), Some("github.com"));
        assert_eq!(repo.owner, "acme");
        assert_eq!(repo.repo, "app");
        assert_eq!(reference.number, 412);
        assert_eq!(key.label(), "acme/app #412");
    }
}
