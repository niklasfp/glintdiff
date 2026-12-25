//! Autolink references: a key prefix plus a URL template, as GitHub's repository setting of the
//! same name. `<prefix><reference>` in a branch name, a commit message or a pull request becomes
//! a link, and names the issue a review belongs to.
//!
//! The model has the same shape, JSON names and validation rules as GitHub's autolinks and as
//! `glintdb`. Patterns are stored per repository in `.git/glintdiff.db`
//! ([`crate::store::ReviewStore::list_autolinks`] and friends). The same validation runs when a
//! pattern is stored and again when it is read for matching, so a row edited with plain SQL
//! cannot produce a link unless it passes too.

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::visible_text::{is_hidden, one_line};

/// Placeholder in a URL template that stands for the reference.
pub const NUM: &str = "<num>";
pub const MAX_PREFIX_CHARS: usize = 32;
pub const MAX_TEMPLATE_BYTES: usize = 500;

/// What a prefix and a template must not contain besides whitespace: a link would not show
/// where it leads.
const HIDDEN: &str = "invisible characters or ones that change the reading direction";

fn default_alphanumeric() -> bool {
    true
}

/// One autolink reference. Serialized as GitHub's API names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Autolink {
    pub key_prefix: String,
    pub url_template: String,
    /// Whether the reference may hold letters as well as digits. GitHub's default is `true`
    /// when the field is absent.
    #[serde(default = "default_alphanumeric")]
    pub is_alphanumeric: bool,
}

impl Autolink {
    /// The link for `reference`, the part that follows the prefix.
    pub fn url_for(&self, reference: &str) -> String {
        self.url_template.replace(NUM, reference)
    }
}

/// Why `link` cannot be stored or used; `None` when it is valid.
pub fn invalid_reason(link: &Autolink) -> Option<String> {
    problem(link).map(|p| format!("autolink '{}': {p}", one_line(&link.key_prefix)))
}

/// [`invalid_reason`] without the pattern's name in front, for a form that shows the message
/// next to the pattern it is about.
pub fn problem(link: &Autolink) -> Option<String> {
    prefix_problem(&link.key_prefix).or_else(|| template_problem(&link.url_template))
}

pub fn is_valid(link: &Autolink) -> bool {
    invalid_reason(link).is_none()
}

/// Rejects a link that [`invalid_reason`] refuses.
pub fn check(link: &Autolink) -> Result<()> {
    match invalid_reason(link) {
        Some(reason) => Err(CoreError::InvalidOperation(reason)),
        None => Ok(()),
    }
}

pub(crate) fn prefix_problem(prefix: &str) -> Option<String> {
    let chars = prefix.chars().count();
    if chars == 0 || chars > MAX_PREFIX_CHARS {
        return Some(format!(
            "the key prefix must be 1 to {MAX_PREFIX_CHARS} characters"
        ));
    }
    if prefix.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Some("the key prefix must not contain whitespace".to_string());
    }
    if prefix.chars().any(is_hidden) {
        return Some(format!("the key prefix must not contain {HIDDEN}"));
    }
    if prefix.contains(NUM) {
        return Some(format!("the key prefix must not contain {NUM}"));
    }
    None
}

pub(crate) fn template_problem(template: &str) -> Option<String> {
    if template.len() > MAX_TEMPLATE_BYTES {
        return Some(format!(
            "the URL template must be at most {MAX_TEMPLATE_BYTES} bytes"
        ));
    }
    if template
        .chars()
        .any(|c| c.is_control() || c.is_whitespace())
    {
        return Some("the URL template must not contain whitespace or control characters".into());
    }
    if template.chars().any(is_hidden) {
        return Some(format!("the URL template must not contain {HIDDEN}"));
    }
    let lower = template.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &template["https://".len()..]
    } else if lower.starts_with("http://") {
        &template["http://".len()..]
    } else {
        return Some("the URL template must be an absolute http or https URL".into());
    };
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if authority.contains('@') {
        return Some("the URL template must not contain a user name or password".into());
    }
    if authority.contains(NUM) {
        return Some(format!("{NUM} must not be part of the host"));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(p) = port
        && (p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Some("the URL template has an invalid port".into());
    }
    let host_ok = !host.is_empty()
        && !host.starts_with(['.', '-'])
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    if !host_ok {
        return Some("the URL template has an invalid host".into());
    }
    if !template.contains(NUM) {
        return Some(format!("the URL template must contain {NUM}"));
    }
    None
}

/// The host of a valid URL template, lowercased and without a port.
pub fn template_host(template: &str) -> Option<String> {
    let rest = template.split_once("://")?.1;
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// What storing one autolink did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upsert {
    Added,
    Updated,
    Unchanged,
}

/// What became of the pattern an edit started from, when the edit gave it another prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replaced {
    /// It was still stored as the edit saw it, and is removed.
    Removed,
    /// It was no longer stored.
    AlreadyGone,
    /// It was changed by someone else since the edit read it, and is left as it is now.
    Kept,
}

/// What an import did to the stored set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ImportStats {
    pub added: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub removed: usize,
}

/// Parses the JSON array that GitHub's list-autolinks endpoint returns; unknown fields are
/// ignored.
pub fn parse_github_json(text: &str) -> Result<Vec<Autolink>> {
    serde_json::from_str::<Vec<Autolink>>(text).map_err(|e| {
        CoreError::Provider(format!(
            "not a JSON array of autolinks (key_prefix, url_template, is_alphanumeric): {e}"
        ))
    })
}

pub(crate) fn link(prefix: &str, template: &str, alnum: bool) -> Autolink {
    Autolink {
        key_prefix: prefix.to_string(),
        url_template: template.to_string(),
        is_alphanumeric: alnum,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_table() {
        let long_template = format!("https://x.example/{}<num>", "a".repeat(500));
        let cases: Vec<(Autolink, bool)> = vec![
            (
                link("PROJ-", "https://jira.example.com/browse/PROJ-<num>", true),
                true,
            ),
            (
                link("#", "http://tracker.example.com:8080/t?id=<num>", false),
                true,
            ),
            (
                link("A", "HTTPS://Tracker.Example/a/<num>/b/<num>#<num>", true),
                true,
            ),
            (
                link("x".repeat(32).as_str(), "https://h.example/<num>", true),
                true,
            ),
            (link("", "https://h.example/<num>", true), false),
            (
                link("x".repeat(33).as_str(), "https://h.example/<num>", true),
                false,
            ),
            (link("A B", "https://h.example/<num>", true), false),
            (link("A\tB", "https://h.example/<num>", true), false),
            (link("A<num>", "https://h.example/<num>", true), false),
            (link("A", "https://h.example/no-placeholder", true), false),
            (link("A", "https://h.example/<NUM>", true), false),
            (link("A", "ftp://h.example/<num>", true), false),
            (link("A", "javascript:alert(<num>)", true), false),
            (link("A", "//h.example/<num>", true), false),
            (link("A", "/browse/<num>", true), false),
            (link("A", "https://user:pw@h.example/<num>", true), false),
            (link("A", "https://user@h.example/<num>", true), false),
            (link("A", "https://h.example/a b/<num>", true), false),
            (link("A", "https://h.example/\n<num>", true), false),
            (link("A", "https://<num>.example/x", true), false),
            (link("A", "https://h.example:<num>/x", true), false),
            (link("A", "https://h.example:99999999/<num>", true), false),
            (link("A", "https:///<num>", true), false),
            (link("A", "https://h_x.example/<num>", true), false),
            (link("A", &long_template, true), false),
            (link("PRÓJ-", "https://h.example/é/<num>", true), true),
            (link("A\u{202e}B-", "https://h.example/<num>", true), false),
            (link("A\u{200b}", "https://h.example/<num>", true), false),
            (link("A\u{2800}", "https://h.example/<num>", true), false),
            (link("A", "https://h.example/\u{2066}<num>", true), false),
            (link("A", "https://h.example/\u{feff}<num>", true), false),
        ];
        for (l, ok) in cases {
            assert_eq!(is_valid(&l), ok, "{l:?}: {:?}", invalid_reason(&l));
        }
    }

    #[test]
    fn invalid_reason_names_the_prefix() {
        let msg = invalid_reason(&link("A", "ftp://x/<num>", true)).unwrap();
        assert!(msg.contains("'A'") && msg.contains("http"), "{msg}");
        assert!(check(&link("A", "ftp://x/<num>", true)).is_err());
        // What cannot be seen in it is written out.
        let msg = invalid_reason(&link("A\u{202e}B", "https://h.example/<num>", true)).unwrap();
        assert!(msg.contains("'A<U+202E>B'"), "{msg}");
        assert!(msg.contains("invisible characters"), "{msg}");
    }

    #[test]
    fn github_json_is_parsed_and_extra_fields_ignored() {
        let fixture = r#"[
          {"id": 1, "key_prefix": "PROJ-", "url_template": "https://jira.example.com/browse/PROJ-<num>", "is_alphanumeric": false},
          {"id": 2, "key_prefix": "TICKET-", "url_template": "https://t.example.com/<num>", "is_alphanumeric": true}
        ]"#;
        assert_eq!(
            parse_github_json(fixture).unwrap(),
            vec![
                link("PROJ-", "https://jira.example.com/browse/PROJ-<num>", false),
                link("TICKET-", "https://t.example.com/<num>", true),
            ]
        );
        let defaulted =
            parse_github_json(r#"[{"key_prefix":"A-","url_template":"https://h.example/<num>"}]"#)
                .unwrap();
        assert!(defaulted[0].is_alphanumeric);
        assert!(parse_github_json("{}").is_err());
        assert!(parse_github_json("not json").is_err());
        assert!(parse_github_json("[]").unwrap().is_empty());
    }

    #[test]
    fn url_and_host_come_from_the_template() {
        let l = link(
            "PROJ-",
            "https://Jira.Example.com:8443/browse/PROJ-<num>?x=<num>",
            false,
        );
        assert_eq!(
            l.url_for("12"),
            "https://Jira.Example.com:8443/browse/PROJ-12?x=12"
        );
        assert_eq!(
            template_host(&l.url_template).as_deref(),
            Some("jira.example.com")
        );
    }
}
