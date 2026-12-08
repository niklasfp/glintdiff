//! The words both frontends show for a queue row, in one place so they cannot drift.
//!
//! Every string here is plain text. A title or login a host wrote is text, never Markdown or
//! markup: [`one_line`] cuts it to a single line before it is shown.

use crate::review_queue::{CiRollup, DiffSize, Known, QueueItem, QueueRow, Reviewer, ThreadCount};

/// A single line of text from a host: whitespace runs become one space and control characters
/// are dropped. The text is never interpreted.
pub fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_control() {
            pending_space = !out.is_empty();
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

/// `+182 −40 · 6 files`, or nothing when the size is not known.
pub fn size_text(size: Option<&DiffSize>) -> String {
    let Some(size) = size else {
        return String::new();
    };
    let files = if size.changed_files == 1 {
        "file"
    } else {
        "files"
    };
    format!(
        "+{} −{} · {} {files}",
        size.additions, size.deletions, size.changed_files
    )
}

/// `2 unresolved`, `no open threads`, or `?` while the count is unknown.
pub fn threads_text(threads: &Known<ThreadCount>) -> String {
    match threads {
        Known::Unknown => "?".to_string(),
        Known::Known(threads) if threads.unresolved == 0 => "no open threads".to_string(),
        Known::Known(threads) => format!("{} unresolved", threads.unresolved),
    }
}

/// `✓`, `✗`, `◔`, nothing for no checks, or `?` while the rollup is unknown.
pub fn ci_badge(ci: &Known<CiRollup>) -> &'static str {
    match ci {
        Known::Unknown => "?",
        Known::Known(CiRollup::Passing) => "✓",
        Known::Known(CiRollup::Failing) => "✗",
        Known::Known(CiRollup::Pending) => "◔",
        Known::Known(CiRollup::None) => "",
    }
}

/// Why the viewer is on the pull request: `you`, `team: platform`, `you · code owner`, or
/// nothing when no request names them.
pub fn why_text(item: &QueueItem, viewer: &str) -> String {
    let mut parts = Vec::new();
    let directly = item
        .requested
        .iter()
        .any(|request| matches!(&request.who, Reviewer::User(login) if login.eq_ignore_ascii_case(viewer)));
    if directly {
        parts.push("you".to_string());
    } else {
        for request in &item.requested {
            if let Reviewer::Team(team) = &request.who {
                let slug = team.rsplit('/').next().unwrap_or(team);
                let text = format!("team: {}", one_line(slug));
                if !parts.contains(&text) {
                    parts.push(text);
                }
            }
        }
    }
    if item.requested.iter().any(|request| request.code_owner) {
        parts.push("code owner".to_string());
    }
    parts.join(" · ")
}

/// What the local checkout and review store add: `not cloned`,
/// `3 of 31 files reviewed · 2 local drafts`, or nothing when there is nothing to say.
pub fn local_line(row: &QueueRow) -> Option<String> {
    let Known::Known(local) = &row.local else {
        return None;
    };
    if local.clone.is_none() {
        return Some("not cloned".to_string());
    }

    let mut parts = Vec::new();
    if local.reviewed_files > 0 {
        match row.item.size.map(|size| size.changed_files) {
            Some(total) if total > 0 => {
                parts.push(format!(
                    "{} of {total} files reviewed",
                    local.reviewed_files
                ));
            }
            _ => parts.push(format!("{} files reviewed", local.reviewed_files)),
        }
    } else if local.flagged_files > 0 {
        parts.push(format!("{} files flagged", local.flagged_files));
    } else if local.open_comments > 0 {
        parts.push(format!("{} open comments", local.open_comments));
    }
    if local.unpublished_comments > 0 {
        parts.push(format!("{} local drafts", local.unpublished_comments));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::*;
    use crate::review_queue::{LocalFacts, QueueAuthor, QueueItemKey};

    fn item(size: Option<DiffSize>) -> QueueItem {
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
            labels: Vec::new(),
            assignees: Vec::new(),
            size,
            review_decision: None,
            requested: Vec::new(),
            involvement: crate::review_queue::Involvement {
                review_requested: false,
                reviewed: false,
            },
            my_review: None,
            threads: Known::Unknown,
            ci: Known::Unknown,
        }
    }

    fn row(local: Known<LocalFacts>) -> QueueRow {
        QueueRow {
            item: item(Some(DiffSize {
                additions: 182,
                deletions: 40,
                changed_files: 31,
            })),
            local,
        }
    }

    fn facts() -> LocalFacts {
        LocalFacts {
            clone: Some(std::path::PathBuf::from("/repos/app")),
            remote: Some("origin".to_string()),
            reviewed_files: 3,
            flagged_files: 0,
            open_comments: 0,
            unpublished_comments: 2,
            last_opened_head: None,
        }
    }

    #[test]
    fn size_threads_and_ci_read_as_both_apps_show_them() {
        let size = DiffSize {
            additions: 182,
            deletions: 40,
            changed_files: 6,
        };
        assert_eq!(size_text(Some(&size)), "+182 −40 · 6 files");
        assert_eq!(
            size_text(Some(&DiffSize {
                additions: 4,
                deletions: 4,
                changed_files: 1,
            })),
            "+4 −4 · 1 file"
        );
        assert_eq!(size_text(None), "");

        assert_eq!(
            threads_text(&Known::Known(ThreadCount {
                unresolved: 2,
                total: 4,
            })),
            "2 unresolved"
        );
        assert_eq!(
            threads_text(&Known::Known(ThreadCount {
                unresolved: 0,
                total: 4,
            })),
            "no open threads"
        );
        assert_eq!(threads_text(&Known::Unknown), "?");

        assert_eq!(ci_badge(&Known::Known(CiRollup::Passing)), "✓");
        assert_eq!(ci_badge(&Known::Known(CiRollup::Failing)), "✗");
        assert_eq!(ci_badge(&Known::Known(CiRollup::Pending)), "◔");
        assert_eq!(ci_badge(&Known::Known(CiRollup::None)), "");
        assert_eq!(ci_badge(&Known::Unknown), "?");
    }

    #[test]
    fn why_text_names_the_request() {
        let mut item = item(None);
        assert_eq!(why_text(&item, "niklas"), "");

        item.requested = vec![crate::review_queue::RequestedReviewer {
            who: Reviewer::Team("acme/platform".to_string()),
            code_owner: false,
        }];
        assert_eq!(why_text(&item, "niklas"), "team: platform");

        item.requested.push(crate::review_queue::RequestedReviewer {
            who: Reviewer::User("niklas".to_string()),
            code_owner: true,
        });
        assert_eq!(why_text(&item, "niklas"), "you · code owner");
    }

    #[test]
    fn local_line_says_what_is_known_locally() {
        let mut local = facts();
        assert_eq!(
            local_line(&row(Known::Known(local.clone()))).as_deref(),
            Some("3 of 31 files reviewed · 2 local drafts")
        );

        local.reviewed_files = 0;
        local.unpublished_comments = 0;
        assert_eq!(local_line(&row(Known::Known(local.clone()))), None);

        local.clone = None;
        assert_eq!(
            local_line(&row(Known::Known(local))).as_deref(),
            Some("not cloned")
        );
        assert_eq!(local_line(&row(Known::Unknown)), None);
    }

    #[test]
    fn one_line_never_leaves_a_line_break() {
        assert_eq!(one_line("maria\n  fixes\ttokens"), "maria fixes tokens");
        assert_eq!(one_line("  padded  "), "padded");
        assert_eq!(one_line("\u{7}bell"), "bell");
    }
}
