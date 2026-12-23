//! What a pull request's host says of it as a whole: who opened it and when, how large it is,
//! whether it still merges, and what each reviewer said last. Kept with the discussion in the
//! review database, so it is there offline too.

use std::cmp::Reverse;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::ReviewState;

/// Whether a pull request can be merged into its base as the two are now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeState {
    /// No conflicts with the base.
    Clean,
    /// The base has changes that conflict with it.
    Conflicts,
    /// The host has not worked it out yet, was not asked, or gave an answer this version does
    /// not know. Nothing is assumed then.
    #[default]
    #[serde(other)]
    Unknown,
}

impl MergeState {
    /// Reads GitHub's `mergeable` (absent or null while it is being worked out) and
    /// `mergeable_state`. The second also says why a merge is blocked for other reasons, which
    /// is not a conflict.
    fn from_github(val: &Value) -> Self {
        match val.get("mergeable").and_then(Value::as_bool) {
            Some(true) => return Self::Clean,
            Some(false) => return Self::Conflicts,
            None => {}
        }
        match val.get("mergeable_state").and_then(Value::as_str) {
            Some("dirty") => Self::Conflicts,
            Some("clean" | "unstable" | "has_hooks" | "behind") => Self::Clean,
            _ => Self::Unknown,
        }
    }
}

/// How much of a pull request's checks was read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChecksRead {
    /// All of them, so none means that none ran.
    All,
    /// The first ones: the host has more.
    Cut,
    /// A request for them failed, was never made, or an older version of GlintDiff stored the
    /// pull request. What is missing says nothing.
    #[default]
    #[serde(other)]
    Unknown,
}

/// What one reviewer said last.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewerVerdict {
    pub author: String,
    pub state: ReviewState,
    pub at: DateTime<Utc>,
}

/// The facts of a pull request. Every field a host does not send stays unknown.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrFacts {
    pub author: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
    pub changed_files: Option<u32>,
    pub merge: MergeState,
    /// Who was asked for a review and has not given one: people, then teams.
    pub requested: Vec<String>,
    /// The latest word of each reviewer, newest first. `None` when it was not read.
    pub verdicts: Option<Vec<ReviewerVerdict>>,
    pub checks_read: ChecksRead,
    /// When the checks shown were read, while a later fetch of the same commit could not read
    /// them all.
    pub checks_kept_from: Option<DateTime<Utc>>,
    /// The commit the pull request's head was at, which its checks are of.
    pub head_sha: Option<String>,
}

impl PrFacts {
    /// Reads what a pull request payload holds (GitHub's REST API, or its MCP server's shorter
    /// form of it). A payload of a list has no size and no merge state.
    pub(crate) fn from_payload(val: &Value) -> Self {
        let login = |v: &Value| v.get("login").and_then(Value::as_str).map(str::to_string);
        let time = |key: &str| {
            val.get(key)
                .and_then(Value::as_str)
                .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
                .map(|at| at.with_timezone(&Utc))
        };
        let count = |key: &str| {
            val.get(key)
                .and_then(Value::as_u64)
                .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
        };
        let named = |key: &str, field: &str| -> Vec<String> {
            val.get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    item.get(field)
                        .and_then(Value::as_str)
                        .or_else(|| item.as_str())
                })
                .map(str::to_string)
                .collect()
        };
        let mut requested = named("requested_reviewers", "login");
        requested.extend(named("requested_teams", "name"));
        Self {
            author: val.get("user").and_then(login),
            created_at: time("created_at"),
            updated_at: time("updated_at"),
            additions: count("additions"),
            deletions: count("deletions"),
            changed_files: count("changed_files"),
            merge: MergeState::from_github(val),
            requested,
            verdicts: None,
            checks_read: ChecksRead::Unknown,
            checks_kept_from: None,
            head_sha: val
                .pointer("/head/sha")
                .and_then(Value::as_str)
                .filter(|sha| !sha.is_empty())
                .map(str::to_string),
        }
    }

    /// Takes what only a payload has, and keeps what was read apart from it.
    pub(crate) fn with_payload(self, payload: PrFacts) -> Self {
        Self {
            verdicts: self.verdicts,
            checks_read: self.checks_read,
            ..payload
        }
    }
}

/// The latest word of each reviewer, newest first, from every submitted review as
/// `(author, state, submitted at)`. A comment after an approval leaves the approval standing;
/// a review that was dismissed no longer counts as one.
pub(crate) fn latest_verdicts(
    reviews: impl IntoIterator<Item = ReviewerVerdict>,
) -> Vec<ReviewerVerdict> {
    let mut reviews: Vec<ReviewerVerdict> = reviews.into_iter().collect();
    reviews.sort_by_key(|r| r.at);
    let mut latest: Vec<ReviewerVerdict> = Vec::new();
    let mut place = std::collections::HashMap::new();
    for review in reviews {
        match place.get(&review.author) {
            None => {
                place.insert(review.author.clone(), latest.len());
                latest.push(review);
            }
            Some(&at) => {
                let held: &mut ReviewerVerdict = &mut latest[at];
                let only_a_comment = review.state == ReviewState::Commented
                    && matches!(
                        held.state,
                        ReviewState::Approved | ReviewState::ChangesRequested
                    );
                if !only_a_comment {
                    *held = review;
                }
            }
        }
    }
    latest.sort_by_key(|r| Reverse(r.at));
    latest
}

/// The seconds between two times a host sends for a check. `None` unless both are there and
/// in order.
pub(crate) fn seconds_between(start: Option<&str>, end: Option<&str>) -> Option<u32> {
    let at = |raw: Option<&str>| DateTime::parse_from_rfc3339(raw?).ok();
    let seconds = (at(end)? - at(start)?).num_seconds();
    // GitHub sends the first year there is for a time it does not have.
    (0..=7 * 24 * 3600)
        .contains(&seconds)
        .then_some(seconds as u32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn said(author: &str, state: ReviewState, minute: i64) -> ReviewerVerdict {
        ReviewerVerdict {
            author: author.into(),
            state,
            at: DateTime::from_timestamp(1_800_000_000 + minute * 60, 0).unwrap(),
        }
    }

    #[test]
    fn a_payload_gives_what_it_has_and_nothing_else() {
        let facts = PrFacts::from_payload(&json!({
            "user": { "login": "alice" },
            "created_at": "2026-01-01T09:00:00Z",
            "updated_at": "2026-01-03T09:00:00Z",
            "additions": 131, "deletions": 12, "changed_files": 9,
            "mergeable": null, "mergeable_state": "unknown",
            "requested_reviewers": [{ "login": "bob" }],
            "requested_teams": [{ "name": "platform" }]
        }));
        assert_eq!(facts.author.as_deref(), Some("alice"));
        assert_eq!((facts.additions, facts.deletions), (Some(131), Some(12)));
        assert_eq!(facts.changed_files, Some(9));
        assert_eq!(facts.requested, ["bob", "platform"]);
        assert_eq!(facts.merge, MergeState::Unknown);
        assert!(facts.created_at < facts.updated_at);
        assert_eq!(PrFacts::from_payload(&json!({})), PrFacts::default());
    }

    #[test]
    fn conflicts_are_known_only_when_the_host_says_so() {
        let state = |val: Value| MergeState::from_github(&val);
        assert_eq!(state(json!({ "mergeable": true })), MergeState::Clean);
        assert_eq!(state(json!({ "mergeable": false })), MergeState::Conflicts);
        assert_eq!(
            state(json!({ "mergeable_state": "dirty" })),
            MergeState::Conflicts
        );
        assert_eq!(
            state(json!({ "mergeable_state": "behind" })),
            MergeState::Clean
        );
        // Blocked by a rule: that says nothing about conflicts.
        assert_eq!(
            state(json!({ "mergeable_state": "blocked" })),
            MergeState::Unknown
        );
        assert_eq!(state(json!({})), MergeState::Unknown);
        // A state a newer version stored is unknown here, not an error.
        let read: MergeState = serde_json::from_str("\"queued\"").unwrap();
        assert_eq!(read, MergeState::Unknown);
    }

    #[test]
    fn the_latest_word_of_each_reviewer_counts() {
        use ReviewState::*;
        let latest = latest_verdicts([
            said("bob", Commented, 5),
            said("alice", ChangesRequested, 1),
            said("alice", Commented, 3),
            said("bob", Approved, 2),
            said("carol", Approved, 1),
            said("carol", Dismissed, 4),
            said("dave", ChangesRequested, 1),
            said("dave", Approved, 9),
        ]);
        let states: Vec<(&str, ReviewState)> = latest
            .iter()
            .map(|v| (v.author.as_str(), v.state))
            .collect();
        assert_eq!(
            states,
            [
                ("dave", Approved),
                ("carol", Dismissed),
                ("bob", Approved),
                ("alice", ChangesRequested),
            ]
        );
    }

    #[test]
    fn a_check_has_a_length_only_when_both_ends_are_known() {
        let start = Some("2026-01-01T10:00:00Z");
        assert_eq!(
            seconds_between(start, Some("2026-01-01T10:02:14Z")),
            Some(134)
        );
        assert_eq!(seconds_between(start, None), None);
        assert_eq!(seconds_between(start, Some("0001-01-01T00:00:00Z")), None);
        assert_eq!(seconds_between(Some("soon"), start), None);
    }
}
