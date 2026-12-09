//! How each tracker's states map onto [`StateCategory`]. The one place a provider's state
//! names are read.

use super::{IssueState, StateCategory};

/// A GitHub issue: open is `Open`; closed as completed (or without a reason) is `Done`;
/// closed as not planned or as a duplicate is `Canceled`. `state_reason` is what GitHub
/// reports (`completed`, `not_planned`, `duplicate`, `reopened`), in any case.
pub fn github_issue_state(state: &str, state_reason: Option<&str>) -> IssueState {
    let reason = state_reason
        .map(|r| r.trim().to_ascii_lowercase())
        .filter(|r| !r.is_empty());
    if !state.eq_ignore_ascii_case("closed") {
        return IssueState {
            category: StateCategory::Open,
            name: "open".to_string(),
            reason,
        };
    }
    let (category, name) = match reason.as_deref() {
        Some("not_planned") => (StateCategory::Canceled, "not planned"),
        Some("duplicate") => (StateCategory::Canceled, "duplicate"),
        _ => (StateCategory::Done, "closed"),
    };
    IssueState {
        category,
        name: name.to_string(),
        reason,
    }
}

/// A GitHub pull request: open or draft is `Open`, merged is `Done`, closed without a merge
/// is `Canceled`.
pub fn github_pull_state(state: &str, draft: bool, merged: bool) -> IssueState {
    let (category, name) = if merged {
        (StateCategory::Done, "merged")
    } else if state.eq_ignore_ascii_case("closed") {
        (StateCategory::Canceled, "closed")
    } else if draft {
        (StateCategory::Open, "draft")
    } else {
        (StateCategory::Open, "open")
    };
    IssueState {
        category,
        name: name.to_string(),
        reason: None,
    }
}

/// A Jira issue by its status category key (`new`, `indeterminate`, `done`): `Open`,
/// `Started`, `Done`, with a done issue whose resolution is "Won't Do" or "Duplicate"
/// `Canceled`. `name` is the status as Jira names it; a missing or unknown category is
/// `Unknown`.
pub fn jira_state(category_key: Option<&str>, name: &str, resolution: Option<&str>) -> IssueState {
    let reason = resolution
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_string);
    let category = match category_key
        .map(|k| k.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("new") => StateCategory::Open,
        Some("indeterminate") => StateCategory::Started,
        Some("done") if reason.as_deref().is_some_and(is_canceling_resolution) => {
            StateCategory::Canceled
        }
        Some("done") => StateCategory::Done,
        _ => StateCategory::Unknown,
    };
    IssueState {
        category,
        name: name.to_string(),
        reason,
    }
}

fn is_canceling_resolution(resolution: &str) -> bool {
    let normal = resolution.replace('\u{2019}', "'").to_ascii_lowercase();
    matches!(normal.trim(), "won't do" | "duplicate")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_issue_states_map_by_state_and_reason() {
        let open = github_issue_state("OPEN", None);
        assert_eq!(
            (open.category, open.name.as_str()),
            (StateCategory::Open, "open")
        );
        let reopened = github_issue_state("open", Some("reopened"));
        assert_eq!(reopened.category, StateCategory::Open);
        assert_eq!(reopened.reason.as_deref(), Some("reopened"));
        for (reason, category, name) in [
            (Some("COMPLETED"), StateCategory::Done, "closed"),
            (None, StateCategory::Done, "closed"),
            (Some("NOT_PLANNED"), StateCategory::Canceled, "not planned"),
            (Some("duplicate"), StateCategory::Canceled, "duplicate"),
        ] {
            let state = github_issue_state("CLOSED", reason);
            assert_eq!(
                (state.category, state.name.as_str()),
                (category, name),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn github_pull_request_states_map_by_draft_and_merge() {
        let cases = [
            (("open", false, false), StateCategory::Open, "open"),
            (("open", true, false), StateCategory::Open, "draft"),
            (("closed", false, true), StateCategory::Done, "merged"),
            (("closed", true, true), StateCategory::Done, "merged"),
            (("closed", false, false), StateCategory::Canceled, "closed"),
        ];
        for ((state, draft, merged), category, name) in cases {
            let got = github_pull_state(state, draft, merged);
            assert_eq!((got.category, got.name.as_str()), (category, name));
        }
    }

    #[test]
    fn jira_states_map_by_status_category_and_resolution() {
        let cases = [
            (Some("new"), None, StateCategory::Open),
            (Some("indeterminate"), None, StateCategory::Started),
            (Some("done"), None, StateCategory::Done),
            (Some("done"), Some("Done"), StateCategory::Done),
            (Some("done"), Some("Won't Do"), StateCategory::Canceled),
            (
                Some("done"),
                Some("Won\u{2019}t Do"),
                StateCategory::Canceled,
            ),
            (Some("done"), Some("Duplicate"), StateCategory::Canceled),
            (Some("undefined"), None, StateCategory::Unknown),
            (None, None, StateCategory::Unknown),
        ];
        for (key, resolution, category) in cases {
            let state = jira_state(key, "Status", resolution);
            assert_eq!(state.category, category, "{key:?} {resolution:?}");
            assert_eq!(state.label(), "Status");
        }
    }
}
