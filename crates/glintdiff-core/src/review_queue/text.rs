//! The words both frontends show for a queue row, in one place so they cannot drift.
//!
//! Every string here is plain text. A title or login a host wrote is text, never Markdown or
//! markup: [`one_line`] cuts it to a single line before it is shown.

use crate::comment_time::Clock;
use crate::review_queue::{
    CiRollup, DiffSize, Known, QueueItem, QueueItemKey, QueueRow, Reviewer, Snooze, SnoozeEnd,
    SnoozeUntil, ThreadCount, changed_since_opened, viewer_involvement,
};
use crate::store::FilesDone;
use crate::visible_text::is_bidi_control;

/// A single line of text from a host: whitespace runs become one space, and control and
/// bidirectional characters become whitespace separators. The text is never interpreted.
pub fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() || ch.is_control() || is_bidi_control(ch) {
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

/// At most `max_chars` characters of [`one_line`]'s text; `…` marks what was left out.
pub fn clipped_line(text: &str, max_chars: usize) -> String {
    let line = one_line(text);
    if line.chars().count() <= max_chars {
        return line;
    }
    let mut out: String = line.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// `+182 −40 · 6 files`, or nothing when the size is not known.
pub fn size_text(size: Option<&DiffSize>) -> String {
    let Some(size) = size else {
        return String::new();
    };
    let files = files_word(u64::from(size.changed_files));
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

/// What a view with no rows to show says: still asking, nothing listed (with or without an
/// account's error above it), no snoozed row, no row at all, or none under the filter.
/// `count` is the view's rows before the filter, `None` while it has no listing.
pub fn empty_view_sentence(
    refreshing: bool,
    count: Option<usize>,
    any_error: bool,
    shows_snoozed: bool,
) -> &'static str {
    match count {
        _ if refreshing => "Asking for the pull requests…",
        None if any_error => "Nothing is listed yet.",
        // A view or filter showing snoozed rows asks no host: r would refresh nothing.
        None | Some(0) if shows_snoozed => "No pull request is snoozed. z on a row snoozes it.",
        None => "Nothing is listed yet. Press r to refresh.",
        Some(0) => "No pull request waits in this view.",
        Some(_) => "No pull request in this view matches the filter.",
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
/// nothing when no request names them. Only the viewer's own requests count.
pub fn why_text(item: &QueueItem, viewer: &str) -> String {
    let involvement = viewer_involvement(item, viewer);
    let mut parts = Vec::new();
    if involvement.directly_requested {
        parts.push("you".to_string());
    } else if involvement.team_requested {
        for request in &item.requested {
            if let Reviewer::Team(team) = &request.who {
                let slug = team.rsplit('/').next().unwrap_or(team);
                let text = format!("team: {}", clipped_line(slug, 60));
                if !parts.contains(&text) {
                    parts.push(text);
                }
            }
        }
        // A capped reviewer list can hide which team, but not that it was one.
        if parts.is_empty() {
            parts.push("team".to_string());
        }
    }
    if involvement.code_owner {
        parts.push("code owner".to_string());
    }
    parts.join(" · ")
}

/// What a row says when its pull request moved on since its review was last opened here
/// ([`changed_since_opened`]).
pub const CHANGED_SINCE_OPENED: &str = "changed since you opened it";

/// What an explicit refresh says on a view that only reads snoozed pull requests
/// (`Source::Held`): it asks no host.
pub const HELD_VIEW_REFRESH_NOTE: &str =
    "This view lists snoozed pull requests from the other views and asks no host.";

/// What the local checkout and review store add: `not cloned`,
/// `changed since you opened it · 3 of 31 files marked reviewed · 2 local drafts`, or nothing
/// when there is nothing to say. `open` is how far the review has come where the app has it
/// open, said in place of the stored marks so that every place says the same.
pub fn local_line(row: &QueueRow, open: Option<FilesDone>) -> Option<String> {
    let Known::Known(local) = &row.local else {
        return None;
    };
    if local.clone.is_none() {
        return Some("not cloned".to_string());
    }

    let mut parts = Vec::new();
    if changed_since_opened(row) == Some(true) {
        parts.push(CHANGED_SINCE_OPENED.to_string());
    }
    let marked = FilesDone::Marked {
        marked: local.reviewed_files,
        total: row.item.size.map(|size| u64::from(size.changed_files)),
    };
    let done = open.filter(|open| open.text().is_some()).unwrap_or(marked);
    parts.extend(done.text());
    let none_done = matches!(
        done,
        FilesDone::Reviewed { reviewed: 0, .. } | FilesDone::Marked { marked: 0, .. }
    );
    if none_done && local.flagged_files > 0 {
        parts.push(format!(
            "{} {} flagged",
            local.flagged_files,
            files_word(local.flagged_files)
        ));
    } else if none_done && local.open_comments > 0 {
        let comments = if local.open_comments == 1 {
            "comment"
        } else {
            "comments"
        };
        parts.push(format!("{} open {comments}", local.open_comments));
    }
    if local.unpublished_comments > 0 {
        let drafts = if local.unpublished_comments == 1 {
            "draft"
        } else {
            "drafts"
        };
        parts.push(format!("{} local {drafts}", local.unpublished_comments));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

/// How long a row stays snoozed: `snoozed until it changes`, `snoozed until tomorrow`, or
/// with the time it ends when that is not the coming midnight.
pub fn snooze_text(snooze: &Snooze, clock: &Clock) -> String {
    match snooze.end {
        SnoozeEnd::Changed { .. } => "snoozed until it changes".to_string(),
        SnoozeEnd::At { at } if at == clock.next_midnight() => "snoozed until tomorrow".to_string(),
        SnoozeEnd::At { at } => format!("snoozed until {}", clock.time_of_day(at)),
    }
}

/// The second line of a row as both apps show it: [`local_line`], then how long the row is
/// snoozed when it is. `None` when there is nothing to say.
pub fn second_line(
    row: &QueueRow,
    open: Option<FilesDone>,
    snooze: Option<&Snooze>,
    clock: &Clock,
) -> Option<String> {
    let parts: Vec<String> = local_line(row, open)
        .into_iter()
        .chain(snooze.map(|snooze| snooze_text(snooze, clock)))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// What the status line says once a pull request is snoozed.
pub fn snoozed_sentence(key: &QueueItemKey, until: SnoozeUntil) -> String {
    let until = match until {
        SnoozeUntil::Changed => "until it changes",
        SnoozeUntil::Tomorrow => "until tomorrow",
    };
    format!(
        "Snoozed {} {until}. It is in the Snoozed view meanwhile; nothing was sent to the host.",
        one_line(&key.label())
    )
}

/// What the status line says once a snoozed pull request is brought back.
pub fn unsnoozed_sentence(key: &QueueItemKey) -> String {
    format!("{} is back in its views.", one_line(&key.label()))
}

/// What the status line says when "Next in Review Queue" finds nothing after `after` in the
/// view `view_name`: the view is done.
pub fn nothing_next_sentence(view_name: &str, after: Option<&QueueItemKey>) -> String {
    let view = clipped_line(view_name, 40);
    match after {
        Some(key) => format!(
            "{view} is done: no pull request with a clone here comes after {}.",
            one_line(&key.label())
        ),
        None => format!("{view} is done: no pull request with a clone here waits in it."),
    }
}

/// What the status line says while "Next in Review Queue" opens `key` from `view_name`.
pub fn next_sentence(view_name: &str, key: &QueueItemKey) -> String {
    format!(
        "Next in {}: opening {}…",
        clipped_line(view_name, 40),
        one_line(&key.label())
    )
}

/// What both apps add to the status line once a review opened from the queue was published:
/// the key that opens the next pull request of `view_name` (`N`). Nothing opens on its own.
pub fn published_next_hint(view_name: &str) -> String {
    format!(
        "N opens the next pull request in {}.",
        clipped_line(view_name, 40)
    )
}

fn files_word(count: u64) -> &'static str {
    if count == 1 { "file" } else { "files" }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::*;
    use crate::review_queue::{
        Involvement, LocalFacts, QueueAuthor, QueueItemKey, RequestedReviewer,
    };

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
            involvement: Involvement {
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
            repository: Some(std::path::PathBuf::from("/repos/app/.git")),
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
    fn why_text_names_only_the_viewers_own_request() {
        let mut item = item(None);
        assert_eq!(why_text(&item, "acme-reviewer"), "");

        // A team request on a row that is not requested of the viewer is not theirs.
        item.requested = vec![RequestedReviewer {
            who: Reviewer::Team("acme/platform".to_string()),
            code_owner: true,
        }];
        assert_eq!(why_text(&item, "acme-reviewer"), "");

        item.involvement.review_requested = true;
        assert_eq!(
            why_text(&item, "acme-reviewer"),
            "team: platform · code owner"
        );

        // Another person's code-owner request is not the viewer's either.
        item.requested = vec![RequestedReviewer {
            who: Reviewer::User("alice".to_string()),
            code_owner: true,
        }];
        item.involvement.review_requested = false;
        assert_eq!(why_text(&item, "acme-reviewer"), "");

        item.requested = vec![RequestedReviewer {
            who: Reviewer::User("acme-reviewer".to_string()),
            code_owner: false,
        }];
        item.involvement.review_requested = true;
        assert_eq!(why_text(&item, "acme-reviewer"), "you");

        item.requested[0].code_owner = true;
        assert_eq!(why_text(&item, "acme-reviewer"), "you · code owner");

        // A capped reviewer list can hide which team, but not that it was one.
        item.requested.clear();
        item.involvement.review_requested = true;
        assert_eq!(why_text(&item, "acme-reviewer"), "team");
    }

    #[test]
    fn local_line_says_what_is_known_locally() {
        let mut local = facts();
        assert_eq!(
            local_line(&row(Known::Known(local.clone())), None).as_deref(),
            Some("3 of 31 files marked reviewed · 2 local drafts")
        );

        local.reviewed_files = 1;
        local.unpublished_comments = 1;
        assert_eq!(
            local_line(&row(Known::Known(local.clone())), None).as_deref(),
            Some("1 of 31 files marked reviewed · 1 local draft")
        );

        local.reviewed_files = 40;
        assert_eq!(
            local_line(&row(Known::Known(local.clone())), None).as_deref(),
            Some("40 files marked reviewed · 1 local draft")
        );

        local.reviewed_files = 1;
        local.unpublished_comments = 0;
        let mut no_size = row(Known::Known(local.clone()));
        no_size.item.size = None;
        assert_eq!(
            local_line(&no_size, None).as_deref(),
            Some("1 file marked reviewed")
        );

        local.reviewed_files = 0;
        local.flagged_files = 1;
        local.open_comments = 0;
        assert_eq!(
            local_line(&row(Known::Known(local.clone())), None).as_deref(),
            Some("1 file flagged")
        );

        local.flagged_files = 0;
        local.open_comments = 1;
        assert_eq!(
            local_line(&row(Known::Known(local.clone())), None).as_deref(),
            Some("1 open comment")
        );

        local.open_comments = 0;
        assert_eq!(local_line(&row(Known::Known(local.clone())), None), None);

        local.clone = None;
        assert_eq!(
            local_line(&row(Known::Known(local)), None).as_deref(),
            Some("not cloned")
        );
        assert_eq!(local_line(&row(Known::Unknown), None), None);
    }

    #[test]
    fn an_open_review_is_said_to_be_reviewed_and_a_stored_one_to_be_marked() {
        let reviewed = |reviewed, total| Some(FilesDone::Reviewed { reviewed, total });
        let known = row(Known::Known(facts()));
        // Two of its three marks are of files that changed since, and the host counts others.
        assert_eq!(
            local_line(&known, reviewed(1, 30)).as_deref(),
            Some("1 of 30 files reviewed · 2 local drafts")
        );
        // None is done, and what else is stored still counts.
        let mut flagged = facts();
        flagged.flagged_files = 1;
        flagged.unpublished_comments = 0;
        assert_eq!(
            local_line(&row(Known::Known(flagged)), reviewed(0, 1)).as_deref(),
            Some("0 of 1 file reviewed · 1 file flagged")
        );
        // Not listed yet: only the marks are known.
        assert_eq!(local_line(&known, reviewed(0, 0)), local_line(&known, None));

        let glance = crate::store::ReviewGlance {
            reviewed_files: 3,
            open_comments: 1,
            ..Default::default()
        };
        assert_eq!(
            glance.line_with(reviewed(1, 30)).as_deref(),
            Some("1 of 30 files reviewed · 1 open comment")
        );
        assert_eq!(
            glance.line().as_deref(),
            Some("3 files marked reviewed · 1 open comment")
        );
    }

    #[test]
    fn one_line_never_leaves_a_line_break_or_a_bidi_control() {
        assert_eq!(one_line("maria\n  fixes\ttokens"), "maria fixes tokens");
        assert_eq!(one_line("  padded  "), "padded");
        assert_eq!(one_line("\u{7}bell"), "bell");
        assert_eq!(one_line("safe\u{202E}txet"), "safe txet");
        assert_eq!(clipped_line("abcdef", 4), "abcd…");
        assert_eq!(clipped_line("abcd", 4), "abcd");
    }

    #[test]
    fn the_local_line_leads_with_a_change_since_the_review_was_opened_here() {
        let mut local = facts();
        local.last_opened_head = Some("0000000".to_string());
        assert_eq!(
            local_line(&row(Known::Known(local.clone())), None).as_deref(),
            Some("changed since you opened it · 3 of 31 files marked reviewed · 2 local drafts")
        );
        local.reviewed_files = 0;
        local.unpublished_comments = 0;
        assert_eq!(
            local_line(&row(Known::Known(local.clone())), None).as_deref(),
            Some("changed since you opened it")
        );
        // Opened at the head the host lists, or never opened here: nothing to say.
        local.last_opened_head = Some("abc123".to_string());
        assert_eq!(local_line(&row(Known::Known(local.clone())), None), None);
        local.last_opened_head = None;
        assert_eq!(local_line(&row(Known::Known(local)), None), None);
    }

    #[test]
    fn a_snoozed_row_says_until_when() {
        let now = Utc.with_ymd_and_hms(2026, 12, 9, 15, 0, 0).unwrap();
        let clock = Clock::fixed(now);
        let key = item(None).key;
        let until_changed = Snooze {
            key: key.clone(),
            end: SnoozeEnd::Changed { updated_at: now },
        };
        let tomorrow = Snooze {
            key: key.clone(),
            end: SnoozeEnd::At {
                at: clock.next_midnight(),
            },
        };
        assert_eq!(
            snooze_text(&until_changed, &clock),
            "snoozed until it changes"
        );
        assert_eq!(snooze_text(&tomorrow, &clock), "snoozed until tomorrow");
        // Read a day later, the same snooze names its time.
        let later = Clock::fixed(now - chrono::Duration::days(1));
        assert_eq!(
            snooze_text(&tomorrow, &later),
            "snoozed until Thu 10 Dec 00:00"
        );

        let mut local = facts();
        local.unpublished_comments = 0;
        assert_eq!(
            second_line(&row(Known::Known(local)), None, Some(&tomorrow), &clock).as_deref(),
            Some("3 of 31 files marked reviewed · snoozed until tomorrow")
        );
        assert_eq!(
            second_line(&row(Known::Unknown), None, Some(&until_changed), &clock).as_deref(),
            Some("snoozed until it changes")
        );
        assert_eq!(second_line(&row(Known::Unknown), None, None, &clock), None);

        assert_eq!(
            snoozed_sentence(&key, SnoozeUntil::Tomorrow),
            "Snoozed acme/app #412 until tomorrow. It is in the Snoozed view meanwhile; nothing \
             was sent to the host."
        );
        assert_eq!(
            unsnoozed_sentence(&key),
            "acme/app #412 is back in its views."
        );
    }

    #[test]
    fn next_in_queue_says_where_it_goes_and_when_a_view_is_done() {
        let key = item(None).key;
        assert_eq!(
            next_sentence("Needs review", &key),
            "Next in Needs review: opening acme/app #412…"
        );
        assert_eq!(
            nothing_next_sentence("Needs review", Some(&key)),
            "Needs review is done: no pull request with a clone here comes after acme/app #412."
        );
        assert_eq!(
            nothing_next_sentence("Needs review", None),
            "Needs review is done: no pull request with a clone here waits in it."
        );
        assert_eq!(
            published_next_hint("Needs review"),
            "N opens the next pull request in Needs review."
        );
    }
}
