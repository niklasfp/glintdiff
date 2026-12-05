//! Folding the card of a comment in the diff to its heading line, for both frontends.
//!
//! A card starts as its state has it: folded once the comment is `Resolved` or `Addressed`,
//! open while it is `Open`. The reviewer can fold or open any card by hand, whatever its
//! state; that choice is stored with the comment ([`crate::store::CardFold`]) and holds until
//! the comment's state changes, which puts the card back to what the new state has. Neither
//! frontend decides whether a card is folded or what its folded line says.

use crate::store::{AuthorKind, CommentState, ReviewComment};

/// Whether a card of a comment in `state` starts folded.
pub fn folded_by_default(state: CommentState) -> bool {
    matches!(state, CommentState::Resolved | CommentState::Addressed)
}

/// Whether the card of `c` is folded: as the reviewer left it, else as its state has it.
pub fn is_folded(c: &ReviewComment) -> bool {
    c.fold
        .collapsed
        .unwrap_or_else(|| folded_by_default(c.state))
}

/// What a fold or an open by hand stores for `c`: the opposite of what its card shows, or
/// `None` when that is what its state has anyway.
pub fn toggled(c: &ReviewComment) -> Option<bool> {
    let folded = !is_folded(c);
    (folded != folded_by_default(c.state)).then_some(folded)
}

/// Whether `c` has a reply someone else wrote after its state last changed: an agent that
/// answers a comment the reviewer resolved, say, or a reply from GitHub. The reviewer's own
/// replies are not news to them. A comment whose state never changed has none, since there
/// is nothing its replies came after.
pub fn has_new_reply(c: &ReviewComment) -> bool {
    let Some(since) = c.fold.state_changed_at else {
        return false;
    };
    c.replies
        .iter()
        .any(|r| r.author_kind != AuthorKind::Human && r.created_at > since)
}

/// What a folded card says when [`has_new_reply`]; the frontends set it apart.
pub const NEW_REPLY: &str = "new reply";

/// How many replies a folded card says it has: `1 reply`, `2 replies`. `None` without
/// replies.
pub fn replies_count(c: &ReviewComment) -> Option<String> {
    match c.replies.len() {
        0 => None,
        1 => Some("1 reply".to_string()),
        n => Some(format!("{n} replies")),
    }
}

/// The line of the body a folded card shows: its first line that is not blank, trimmed. The
/// frontend cuts it to the room it has.
pub fn first_line(body: &str) -> &str {
    body.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{CardFold, CommentReply};
    use chrono::{Duration, Utc};

    fn comment(state: CommentState) -> ReviewComment {
        let mut c = crate::store::sample_file_comments("src/lib.rs").remove(0);
        c.state = state;
        c.replies.clear();
        c.fold = CardFold::default();
        c
    }

    fn reply(c: &ReviewComment, at: chrono::DateTime<Utc>) -> CommentReply {
        CommentReply {
            id: c.replies.len() as i64 + 1,
            comment_id: c.id,
            author_kind: AuthorKind::Agent,
            author_name: "assistant".into(),
            body: "Done.".into(),
            created_at: at,
        }
    }

    #[test]
    fn resolved_and_addressed_cards_start_folded() {
        assert!(!is_folded(&comment(CommentState::Open)));
        assert!(is_folded(&comment(CommentState::Addressed)));
        assert!(is_folded(&comment(CommentState::Resolved)));
    }

    #[test]
    fn any_card_folds_and_opens_by_hand() {
        for state in [
            CommentState::Open,
            CommentState::Addressed,
            CommentState::Resolved,
        ] {
            let mut c = comment(state);
            let shown = is_folded(&c);
            c.fold.collapsed = toggled(&c);
            assert_eq!(is_folded(&c), !shown, "{state:?}");
            // Back to what its state has, nothing is stored.
            c.fold.collapsed = toggled(&c);
            assert_eq!(is_folded(&c), shown, "{state:?}");
            assert_eq!(c.fold.collapsed, None, "{state:?}");
        }
    }

    #[test]
    fn a_reply_after_the_last_change_of_state_is_new() {
        let mut c = comment(CommentState::Resolved);
        let changed = Utc::now();
        c.replies.push(reply(&c, changed - Duration::minutes(5)));
        // The state never changed as far as the store knows: nothing is new.
        assert!(!has_new_reply(&c));
        c.fold.state_changed_at = Some(changed);
        assert!(!has_new_reply(&c));
        assert_eq!(replies_count(&c).as_deref(), Some("1 reply"));
        // The reviewer's own reply after it is not news to them.
        let mut own = reply(&c, changed + Duration::minutes(1));
        own.author_kind = AuthorKind::Human;
        c.replies.push(own);
        assert!(!has_new_reply(&c));
        c.replies.push(reply(&c, changed + Duration::minutes(2)));
        assert!(has_new_reply(&c));
        assert_eq!(replies_count(&c).as_deref(), Some("3 replies"));
        assert_eq!(replies_count(&comment(CommentState::Open)), None);
    }

    #[test]
    fn the_folded_line_is_the_first_line_with_text() {
        assert_eq!(first_line("\n  Rename this.\nAnd that."), "Rename this.");
        assert_eq!(first_line(""), "");
    }
}
