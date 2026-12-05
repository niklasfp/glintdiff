//! Comment labels: the word and colon a review comment starts with (`nit: trailing space`).
//!
//! Five system labels are always there, first and in this order: `blocker`, `change`,
//! `question`, `nit` and `comment` ([`SystemLabel`]). `blocker` is the only one that blocks. The user
//! adds custom labels after them in `[comments] labels` ([`LabelSet::from_config`]). A comment
//! stores its label as text and whether it blocks, so a stored comment means what it meant
//! when it was written, whatever the configuration says later; a label that is not
//! configured (typed in, or removed from the configuration since) is kept as written.
//!
//! [`parse_label_prefix`] is the one place that decides what a prefix is. Both composers,
//! the review tools and the MCP server call it; nothing else reads a label out of text.

use std::fmt;

use serde::{Deserialize, Serialize};

/// The longest a label may be, in characters.
pub const MAX_LABEL_CHARS: usize = 24;

/// The theme's key for the colour of a label without one of its own (`[tags] custom`), which
/// no configured label may therefore be called.
pub const RESERVED_COLOUR_KEY: &str = "custom";

/// The label a comment gets when nothing chose another.
pub const DEFAULT_LABEL: &str = "comment";

/// The longest body [`LabelPick`] keeps a copy of: a label, a decoration and the colon fit.
const MAX_PREFIX_BYTES: usize = 64;

/// One of the five labels every review has. They cannot be removed, renamed or redefined,
/// and keep their order, icon and theme colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemLabel {
    Blocker,
    Change,
    Question,
    Nit,
    /// A remark that asks for nothing. It is written without a prefix outside the apps.
    Comment,
}

impl SystemLabel {
    /// The five, in the order of the composer's row.
    pub const ALL: [Self; 5] = [
        Self::Blocker,
        Self::Change,
        Self::Question,
        Self::Nit,
        Self::Comment,
    ];

    /// The stored, written and published name (`question`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Blocker => "blocker",
            Self::Change => "change",
            Self::Question => "question",
            Self::Nit => "nit",
            Self::Comment => "comment",
        }
    }

    /// The system label called `name`, if it is one.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.as_str() == name)
    }

    /// Whether a comment with this label blocks unless it says otherwise.
    pub const fn blocks(self) -> bool {
        matches!(self, Self::Blocker)
    }

    /// The icon the desktop app draws for it. Reserved: no custom label gets one of these.
    pub const fn icon(self) -> LabelIcon {
        match self {
            Self::Blocker => LabelIcon::Stop,
            Self::Change => LabelIcon::Pencil,
            Self::Question => LabelIcon::Question,
            Self::Nit => LabelIcon::Dot,
            Self::Comment => LabelIcon::Comment,
        }
    }
}

/// The icons a label can have in the desktop app. The terminal draws no icons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LabelIcon {
    /// `blocker`'s.
    Stop,
    /// `change`'s.
    Pencil,
    /// `question`'s.
    Question,
    /// `nit`'s.
    Dot,
    /// `comment`'s.
    Comment,
    Star,
    Lightbulb,
    Note,
    Check,
    Bookmark,
    Flag,
    /// The icon of a label without one, with an unknown one, and of a label that is not
    /// configured.
    #[default]
    Neutral,
}

impl LabelIcon {
    /// The icons a custom label may name, in the order Settings steps through them.
    pub const CUSTOM: [Self; 6] = [
        Self::Star,
        Self::Lightbulb,
        Self::Note,
        Self::Check,
        Self::Bookmark,
        Self::Flag,
    ];

    /// The name written in `config.toml`. `None` for the neutral icon, which is written as
    /// no icon at all.
    pub const fn name(self) -> Option<&'static str> {
        Some(match self {
            Self::Stop => "stop",
            Self::Pencil => "pencil",
            Self::Question => "question",
            Self::Dot => "dot",
            Self::Comment => "comment",
            Self::Star => "star",
            Self::Lightbulb => "lightbulb",
            Self::Note => "note",
            Self::Check => "check",
            Self::Bookmark => "bookmark",
            Self::Flag => "flag",
            Self::Neutral => return None,
        })
    }

    /// The custom icon called `name`. The system labels' icons are not among them.
    pub fn custom_from_name(name: &str) -> Option<Self> {
        Self::CUSTOM.into_iter().find(|i| i.name() == Some(name))
    }

    /// Whether `name` is one of the system labels' icons.
    pub fn is_reserved_name(name: &str) -> bool {
        SystemLabel::ALL
            .into_iter()
            .any(|l| l.icon().name() == Some(name))
    }

    /// The next icon a custom label can have, after the last the neutral one, then the first.
    pub fn next_custom(self) -> Self {
        match Self::CUSTOM.iter().position(|i| *i == self) {
            Some(i) if i + 1 < Self::CUSTOM.len() => Self::CUSTOM[i + 1],
            Some(_) => Self::Neutral,
            None => Self::CUSTOM[0],
        }
    }
}

/// Whether `name` is a label: a lowercase word of at most [`MAX_LABEL_CHARS`] characters,
/// `[a-z][a-z0-9-]*`.
pub fn is_label_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && name.len() <= MAX_LABEL_CHARS
}

/// Why `name` is not a label, in a sentence that says what is allowed. `None` when it is one.
pub fn label_name_problem(name: &str) -> Option<String> {
    if is_label_name(name) {
        return None;
    }
    if name.is_empty() {
        return Some("a label needs a name".to_string());
    }
    if name.len() > MAX_LABEL_CHARS {
        return Some(format!("a label is at most {MAX_LABEL_CHARS} characters"));
    }
    Some("a label is a lowercase word: a letter a-z, then letters, digits or '-'".to_string())
}

/// A label the user configured, after the system labels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomLabel {
    pub name: String,
    pub icon: LabelIcon,
    /// Whether a comment with this label blocks unless it says otherwise.
    pub blocking: bool,
}

/// One label of the composer's row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LabelChoice<'a> {
    pub name: &'a str,
    pub icon: LabelIcon,
    pub blocking: bool,
    /// Whether it is one of the five system labels.
    pub system: bool,
}

/// The labels of the composer's row: the five system labels, then the configured ones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LabelSet {
    custom: Vec<CustomLabel>,
}

impl LabelSet {
    /// The five system labels and nothing else: what a missing `[comments]` gives.
    pub fn system() -> Self {
        Self::default()
    }

    /// The system labels followed by `custom`. A custom label named after a system label,
    /// or after one before it, is left out.
    pub fn with_custom(custom: impl IntoIterator<Item = CustomLabel>) -> Self {
        let mut set = Self::default();
        for label in custom {
            if is_label_name(&label.name) && !set.contains(&label.name) {
                set.custom.push(label);
            }
        }
        set
    }

    /// The configured labels, in their order.
    pub fn custom(&self) -> &[CustomLabel] {
        &self.custom
    }

    /// Every label of the row, the system labels first.
    pub fn choices(&self) -> impl Iterator<Item = LabelChoice<'_>> + '_ {
        SystemLabel::ALL
            .into_iter()
            .map(|l| LabelChoice {
                name: l.as_str(),
                icon: l.icon(),
                blocking: l.blocks(),
                system: true,
            })
            .chain(self.custom.iter().map(|c| LabelChoice {
                name: &c.name,
                icon: c.icon,
                blocking: c.blocking,
                system: false,
            }))
    }

    /// Whether `name` is a system or configured label.
    pub fn contains(&self, name: &str) -> bool {
        SystemLabel::from_name(name).is_some() || self.custom.iter().any(|c| c.name == name)
    }

    /// The icon of `name`: the neutral icon for a label that is not configured.
    pub fn icon(&self, name: &str) -> LabelIcon {
        match SystemLabel::from_name(name) {
            Some(system) => system.icon(),
            None => self
                .custom
                .iter()
                .find(|c| c.name == name)
                .map_or(LabelIcon::Neutral, |c| c.icon),
        }
    }

    /// Whether a comment labelled `name` blocks unless it says otherwise. A label that is not
    /// configured does not.
    pub fn default_blocking(&self, name: &str) -> bool {
        match SystemLabel::from_name(name) {
            Some(system) => system.blocks(),
            None => self
                .custom
                .iter()
                .find(|c| c.name == name)
                .is_some_and(|c| c.blocking),
        }
    }

    /// The label after `name` in the row, the first after the last. A label that is not in
    /// the row is followed by the first.
    pub fn next(&self, name: &str) -> &str {
        let names: Vec<&str> = self.choices().map(|c| c.name).collect();
        match names.iter().position(|n| *n == name) {
            Some(i) => names[(i + 1) % names.len()],
            None => names[0],
        }
    }

    /// The prefix a comment is written with outside the apps (a published body, an export):
    /// `nit:`, with `(blocking)` or `(non-blocking)` when `blocking` is not what the label
    /// does by default. Empty for a `comment` that does not block: it asks for nothing, and
    /// a reader needs no label to know that.
    pub fn prefix(&self, name: &str, blocking: bool) -> String {
        if name == SystemLabel::Comment.as_str() && !blocking {
            String::new()
        } else if blocking == self.default_blocking(name) {
            format!("{name}:")
        } else if blocking {
            format!("{name} (blocking):")
        } else {
            format!("{name} (non-blocking):")
        }
    }

    /// `body` written with its label in front: `nit: trailing space`, and a `comment` that
    /// does not block as the body alone.
    pub fn written(&self, name: &str, blocking: bool, body: &str) -> String {
        let prefix = self.prefix(name, blocking);
        if prefix.is_empty() {
            body.to_string()
        } else {
            format!("{prefix} {body}")
        }
    }

    /// The labels from `[comments] labels`, and a warning for each entry that is left out
    /// or changed. An entry that is not a table, has no name or an invalid one, is named
    /// after a system label, or repeats an earlier name is left out; an unknown icon, or one
    /// of the system labels', becomes the neutral icon.
    pub fn from_config(entries: &[toml::Value]) -> (Self, Vec<String>) {
        let mut set = Self::default();
        let mut warnings = Vec::new();
        for entry in read_config_entries(entries) {
            warnings.extend(entry.warnings);
            set.custom.extend(entry.label);
        }
        (set, warnings)
    }

    /// The `[comments] labels` entries that give these custom labels.
    pub fn to_config(&self) -> Vec<toml::Value> {
        self.custom
            .iter()
            .map(|c| {
                let mut table = toml::map::Map::new();
                table.insert("name".to_string(), toml::Value::String(c.name.clone()));
                if let Some(icon) = c.icon.name() {
                    table.insert("icon".to_string(), toml::Value::String(icon.to_string()));
                }
                if c.blocking {
                    table.insert("blocking".to_string(), toml::Value::Boolean(true));
                }
                toml::Value::Table(table)
            })
            .collect()
    }
}

/// One entry of `[comments] labels` as [`LabelSet::from_config`] reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigEntry {
    /// The label it gives; `None` for an entry that is left out.
    pub label: Option<CustomLabel>,
    /// Why it is left out or what was changed about it, each as `comments.labels[i] …`.
    pub warnings: Vec<String>,
}

/// Every entry of `[comments] labels`, in order, with what it gives and its warnings. An entry
/// is read in the light of those before it: the second of two with one name is left out.
pub fn read_config_entries(entries: &[toml::Value]) -> Vec<ConfigEntry> {
    let mut set = LabelSet::default();
    let mut read = Vec::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        let mut warnings = Vec::new();
        let label = read_entry(i, entry, &set, &mut warnings);
        set.custom.extend(label.clone());
        read.push(ConfigEntry { label, warnings });
    }
    read
}

/// The label entry `i` gives after the labels in `set`, with its warnings added to `warnings`.
fn read_entry(
    i: usize,
    entry: &toml::Value,
    set: &LabelSet,
    warnings: &mut Vec<String>,
) -> Option<CustomLabel> {
    let at = format!("comments.labels[{i}]");
    let Some(table) = entry.as_table() else {
        warnings.push(format!("{at}: not a label table, skipped"));
        return None;
    };
    let Some(name) = table.get("name").and_then(toml::Value::as_str) else {
        warnings.push(format!("{at}: no name, skipped"));
        return None;
    };
    let at = format!("{at} \"{name}\"");
    if let Some(problem) = label_name_problem(name) {
        warnings.push(format!("{at}: {problem}, skipped"));
        return None;
    }
    if SystemLabel::from_name(name).is_some() {
        warnings.push(format!(
            "{at}: \"{name}\" is a built-in label and cannot be redefined, skipped"
        ));
        return None;
    }
    if name == RESERVED_COLOUR_KEY {
        warnings.push(format!(
            "{at}: \"{RESERVED_COLOUR_KEY}\" is reserved for the colour of other labels, skipped"
        ));
        return None;
    }
    if set.contains(name) {
        warnings.push(format!("{at}: the label is listed twice, skipped"));
        return None;
    }
    for key in table.keys() {
        if !matches!(key.as_str(), "name" | "icon" | "blocking") {
            warnings.push(format!(
                    "{at}: unknown key \"{key}\" ignored (a label has name, icon and blocking; its colour comes from the theme)"
                ));
        }
    }
    let blocking = match table.get("blocking") {
        None => false,
        Some(toml::Value::Boolean(b)) => *b,
        Some(_) => {
            warnings.push(format!("{at}: blocking must be true or false, skipped"));
            return None;
        }
    };
    let icon = match table.get("icon") {
        None => LabelIcon::Neutral,
        Some(value) => match value.as_str() {
            Some(icon) => match LabelIcon::custom_from_name(icon) {
                Some(icon) => icon,
                None if LabelIcon::is_reserved_name(icon) => {
                    warnings.push(format!(
                        "{at}: icon \"{icon}\" belongs to a built-in label, using the default icon"
                    ));
                    LabelIcon::Neutral
                }
                None => {
                    warnings.push(format!(
                        "{at}: unknown icon \"{icon}\", using the default icon"
                    ));
                    LabelIcon::Neutral
                }
            },
            None => {
                warnings.push(format!("{at}: icon must be a name, using the default icon"));
                LabelIcon::Neutral
            }
        },
    };
    Some(CustomLabel {
        name: name.to_string(),
        icon,
        blocking,
    })
}

/// What a label prefix said: the label, and whether the comment blocks when a decoration
/// said so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelPrefix<'a> {
    pub label: &'a str,
    /// `Some(true)` for `(blocking)`, `Some(false)` for `(non-blocking)`, `None` without a
    /// decoration.
    pub blocking: Option<bool>,
    /// The text after the prefix and the whitespace that follows it.
    pub rest: &'a str,
}

impl LabelPrefix<'_> {
    /// Whether the comment blocks: the decoration when there is one, else the label's default
    /// in `labels`.
    pub fn blocks(&self, labels: &LabelSet) -> bool {
        self.blocking
            .unwrap_or_else(|| labels.default_blocking(self.label))
    }
}

/// Reads a label prefix at the very start of `text`: a label ([`is_label_name`]), then
/// optionally spaces and `(blocking)` or `(non-blocking)`, then `:` and at least one
/// whitespace character. Anything else is ordinary text and gives `None`: `Note: …`,
/// `https://…`, `fn main():`, `nit:` at the end of the text, and a decoration other than
/// those two (`change (security): …`).
pub fn parse_label_prefix(text: &str) -> Option<LabelPrefix<'_>> {
    let word_end = text
        .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
        .unwrap_or(text.len());
    let label = &text[..word_end];
    if !is_label_name(label) {
        return None;
    }
    let mut after = &text[word_end..];
    let mut blocking = None;
    let spaced = after.trim_start_matches(' ');
    if let Some(inner) = spaced.strip_prefix('(') {
        let close = inner.find(')')?;
        blocking = Some(match &inner[..close] {
            "blocking" => true,
            "non-blocking" => false,
            _ => return None,
        });
        after = &inner[close + 1..];
    }
    let after_colon = after.strip_prefix(':')?;
    if !after_colon.starts_with(char::is_whitespace) {
        return None;
    }
    Some(LabelPrefix {
        label,
        blocking,
        rest: after_colon.trim_start(),
    })
}

/// A comment's label and blocking, for display: `nit` or `change · blocking`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LabelText<'a> {
    pub label: &'a str,
    pub blocking: bool,
}

impl fmt::Display for LabelText<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label)?;
        if self.blocking {
            f.write_str(" · blocking")?;
        }
        Ok(())
    }
}

/// The name both apps show for a label: the label with its first letter in upper case
/// (`Question`, `Praise`). Display only; the label is stored, written and published as it is.
pub fn display_name(label: &str) -> String {
    let mut chars = label.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The order of labels in a list: the five system labels in their order, then every other
/// label by name.
pub fn label_order(a: &str, b: &str) -> std::cmp::Ordering {
    let rank =
        |name: &str| SystemLabel::from_name(name).map_or(SystemLabel::ALL.len(), |l| l as usize);
    rank(a).cmp(&rank(b)).then_with(|| a.cmp(b))
}

/// The label of a comment being written, for both composers: picked in the row (`Tab`, a
/// press) or by a prefix at the start of the body, with the decoration that prefix carried.
///
/// A prefix is taken from the body in two cases only. The body is `nit:` and the whitespace
/// typed after the colon, and nothing else (`edited`). Or a paste lands in an empty body
/// and starts with a prefix (`pasted`). Text already in the body is never read again, so
/// `nit: ` left over after deleting the rest stays text. Only a label of the set is taken: an
/// unknown word before a colon is ordinary text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelPick {
    label: String,
    /// What a `(blocking)` or `(non-blocking)` prefix said, until another label is picked.
    blocking: Option<bool>,
    /// The body as it was last seen, while it is short enough to be a prefix and nothing
    /// more; `None` once it is longer.
    seen: Option<String>,
}

impl Default for LabelPick {
    fn default() -> Self {
        Self::new(DEFAULT_LABEL)
    }
}

impl LabelPick {
    /// `label`, with its default blocking.
    pub fn new(label: &str) -> Self {
        Self {
            label: label.to_string(),
            blocking: None,
            seen: Some(String::new()),
        }
    }

    /// The pick of a stored comment being edited: its `label` and `blocking`, with the stored
    /// body treated as seen before any typing, so text the comment holds (`nit:` and the space
    /// typed after it) stays text and is never read as a new prefix. Once the body has been
    /// changed, prefixes are read as when writing: a body emptied by hand takes one.
    pub fn for_edit(label: &str, blocking: bool, labels: &LabelSet) -> Self {
        Self {
            label: label.to_string(),
            blocking: (blocking != labels.default_blocking(label)).then_some(blocking),
            // Not the body itself: the first change of the body is never read as a prefix
            // typed after it.
            seen: None,
        }
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    /// Makes the comment block when it does not and the reverse (`Ctrl-B` in both composers),
    /// until another label is picked.
    pub fn toggle_blocking(&mut self, labels: &LabelSet) {
        let blocks = !self.blocks(labels);
        self.blocking = (blocks != labels.default_blocking(&self.label)).then_some(blocks);
    }

    /// Picks `label`, with its default blocking.
    pub fn select(&mut self, label: &str) {
        self.label = label.to_string();
        self.blocking = None;
    }

    /// Picks the label after this one in the row, the first after the last.
    pub fn cycle(&mut self, labels: &LabelSet) {
        let next = labels.next(&self.label).to_string();
        self.select(&next);
    }

    /// Whether the comment blocks: what its prefix said, else the label's default.
    pub fn blocks(&self, labels: &LabelSet) -> bool {
        self.blocking
            .unwrap_or_else(|| labels.default_blocking(&self.label))
    }

    /// Called after every change of the body. When the change typed the whitespace after a
    /// prefix that is the whole body (`nit: `, `change (blocking): `) and its label is in
    /// `labels`, picks that label and returns `true`: the caller then empties the body.
    pub fn edited(&mut self, body: &str, labels: &LabelSet) -> bool {
        // The edit typed one whitespace character right after the colon that ended the body.
        let typed_space = self.seen.as_deref().is_some_and(|before| {
            before.ends_with(':')
                && body
                    .strip_prefix(before)
                    .is_some_and(|added| added.chars().count() == 1 && added.trim().is_empty())
        });
        self.seen = (body.len() <= MAX_PREFIX_BYTES).then(|| body.to_string());
        if !typed_space {
            return false;
        }
        match parse_label_prefix(body) {
            Some(prefix) if prefix.rest.is_empty() && labels.contains(prefix.label) => {
                self.label = prefix.label.to_string();
                self.blocking = prefix.blocking;
                self.seen = Some(String::new());
                true
            }
            _ => false,
        }
    }

    /// Called before `text` is pasted into `body`. When the body is empty and the text starts
    /// with the prefix of a label in `labels`, picks that label and returns the text after the
    /// prefix, which the caller pastes instead. `None` pastes `text` as it is.
    pub fn pasted<'t>(&mut self, body: &str, text: &'t str, labels: &LabelSet) -> Option<&'t str> {
        if !body.is_empty() {
            return None;
        }
        let prefix = parse_label_prefix(text).filter(|p| labels.contains(p.label))?;
        self.label = prefix.label.to_string();
        self.blocking = prefix.blocking;
        Some(prefix.rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn custom(name: &str, icon: LabelIcon, blocking: bool) -> CustomLabel {
        CustomLabel {
            name: name.to_string(),
            icon,
            blocking,
        }
    }

    #[test]
    fn a_prefix_is_a_lowercase_word_a_colon_and_whitespace() {
        let p = parse_label_prefix("nit: trailing space").unwrap();
        assert_eq!(
            (p.label, p.blocking, p.rest),
            ("nit", None, "trailing space")
        );
        let p = parse_label_prefix("blocker:\n\nthis overflows").unwrap();
        assert_eq!((p.label, p.rest), ("blocker", "this overflows"));
        let p = parse_label_prefix("praise: nice").unwrap();
        assert_eq!(p.label, "praise");
        let p = parse_label_prefix("follow-up2: later").unwrap();
        assert_eq!(p.label, "follow-up2");
        let p = parse_label_prefix("nit: ").unwrap();
        assert_eq!(p.rest, "");
    }

    #[test]
    fn text_that_only_contains_a_colon_is_not_a_prefix() {
        for text in [
            "Note: capital letters are text",
            "https://example.com/a:b",
            "fn main(): the entry point",
            "nit:",
            "nit:no space",
            "",
            ":",
            " nit: leading space",
            "1nit: digit first",
            "-nit: dash first",
            "nit : space before the colon",
            "a-very-long-label-name-xyz: twenty-five characters",
            "ünïcode: x",
            "time 10:30 is fine",
        ] {
            assert_eq!(parse_label_prefix(text), None, "{text}");
        }
        assert!(parse_label_prefix("a-very-long-label-name-x: 24 characters").is_some());
    }

    #[test]
    fn blocking_and_non_blocking_decorations_are_understood_and_nothing_else() {
        let p = parse_label_prefix("change (blocking): fix this").unwrap();
        assert_eq!(
            (p.label, p.blocking, p.rest),
            ("change", Some(true), "fix this")
        );
        let p = parse_label_prefix("blocker(non-blocking): later").unwrap();
        assert_eq!((p.label, p.blocking), ("blocker", Some(false)));
        for text in [
            "change (security): x",
            "change (blocking, security): x",
            "change (blocking) : x",
            "change (blocking):x",
            "change (blocking",
            "change (Blocking): x",
        ] {
            assert_eq!(parse_label_prefix(text), None, "{text}");
        }
    }

    #[test]
    fn the_row_is_the_system_labels_then_the_custom_ones_in_order() {
        let set = LabelSet::with_custom([
            custom("praise", LabelIcon::Star, false),
            custom("security", LabelIcon::Lightbulb, true),
            custom("nit", LabelIcon::Flag, true),
        ]);
        let names: Vec<_> = set.choices().map(|c| c.name).collect();
        assert_eq!(
            names,
            [
                "blocker", "change", "question", "nit", "comment", "praise", "security"
            ]
        );
        assert_eq!(set.icon("nit"), LabelIcon::Dot);
        assert!(!set.default_blocking("nit"));
        assert!(set.default_blocking("blocker"));
        assert!(set.default_blocking("security"));
        assert!(!set.default_blocking("unknown"));
        assert_eq!(set.icon("unknown"), LabelIcon::Neutral);
        assert_eq!(set.next("nit"), "comment");
        assert_eq!(set.next("comment"), "praise");
        assert_eq!(set.next("security"), "blocker");
        assert_eq!(set.next("unknown"), "blocker");
        assert_eq!(LabelSet::system().next("comment"), "blocker");
    }

    #[test]
    fn the_written_prefix_carries_a_decoration_only_where_it_differs_from_the_default() {
        let set = LabelSet::with_custom([custom("security", LabelIcon::Flag, true)]);
        assert_eq!(set.written("blocker", true, "x"), "blocker: x");
        assert_eq!(
            set.written("blocker", false, "x"),
            "blocker (non-blocking): x"
        );
        assert_eq!(set.written("change", true, "x"), "change (blocking): x");
        assert_eq!(set.written("security", true, "x"), "security: x");
        assert_eq!(set.written("other", false, "x"), "other: x");
        assert_eq!(set.written("other", true, "x"), "other (blocking): x");
        // A plain remark is its body alone; one that blocks says so.
        assert_eq!(set.written("comment", false, "x"), "x");
        assert_eq!(set.written("comment", true, "x"), "comment (blocking): x");
    }

    #[test]
    fn config_entries_that_are_invalid_are_skipped_with_a_warning_naming_them() {
        let entries: toml::Value = toml::from_str(
            r#"labels = [
                { name = "praise", icon = "star" },
                { name = "nit", icon = "flag", blocking = true },
                { name = "Bad Name" },
                "just text",
                { icon = "star" },
                { name = "praise" },
                { name = "security", icon = "lightbulb", blocking = true },
                { name = "sparkly", icon = "sparkle" },
                { name = "halt", icon = "stop" },
                { name = "odd", blocking = "yes" },
                { name = "custom" },
                { name = "tinted", color = "red" },
            ]"#,
        )
        .unwrap();
        let entries = entries["labels"].as_array().unwrap();
        let (set, warnings) = LabelSet::from_config(entries);
        assert_eq!(
            set.custom(),
            [
                custom("praise", LabelIcon::Star, false),
                custom("security", LabelIcon::Lightbulb, true),
                custom("sparkly", LabelIcon::Neutral, false),
                custom("halt", LabelIcon::Neutral, false),
                custom("tinted", LabelIcon::Neutral, false),
            ]
        );
        // The system label is unchanged by the entry named after it.
        assert_eq!(set.icon("nit"), LabelIcon::Dot);
        assert!(!set.default_blocking("nit"));
        assert_eq!(
            warnings,
            [
                "comments.labels[1] \"nit\": \"nit\" is a built-in label and cannot be redefined, skipped",
                "comments.labels[2] \"Bad Name\": a label is a lowercase word: a letter a-z, then letters, digits or '-', skipped",
                "comments.labels[3]: not a label table, skipped",
                "comments.labels[4]: no name, skipped",
                "comments.labels[5] \"praise\": the label is listed twice, skipped",
                "comments.labels[7] \"sparkly\": unknown icon \"sparkle\", using the default icon",
                "comments.labels[8] \"halt\": icon \"stop\" belongs to a built-in label, using the default icon",
                "comments.labels[9] \"odd\": blocking must be true or false, skipped",
                "comments.labels[10] \"custom\": \"custom\" is reserved for the colour of other labels, skipped",
                "comments.labels[11] \"tinted\": unknown key \"color\" ignored (a label has name, icon and blocking; its colour comes from the theme)",
            ]
        );
        let (again, none) = LabelSet::from_config(&set.to_config());
        assert_eq!(again, set);
        assert!(none.is_empty());
    }

    #[test]
    fn no_entries_are_the_five_system_labels() {
        let (set, warnings) = LabelSet::from_config(&[]);
        assert_eq!(set, LabelSet::system());
        assert!(warnings.is_empty());
        assert_eq!(set.choices().count(), 5);
    }

    #[test]
    fn labels_show_with_a_capital_first_letter() {
        let shown: Vec<_> = SystemLabel::ALL
            .iter()
            .map(|l| display_name(l.as_str()))
            .collect();
        assert_eq!(shown, ["Blocker", "Change", "Question", "Nit", "Comment"]);
        assert_eq!(display_name("follow-up"), "Follow-up");
        assert_eq!(display_name(""), "");
    }

    #[test]
    fn labels_order_system_first_then_by_name() {
        let mut names = vec!["praise", "nit", "alpha", "blocker", "question", "change"];
        names.sort_by(|a, b| label_order(a, b));
        assert_eq!(
            names,
            ["blocker", "change", "question", "nit", "alpha", "praise"]
        );
    }

    #[test]
    fn custom_icons_step_through_the_set_and_the_neutral_icon() {
        let mut icon = LabelIcon::Neutral;
        let mut seen = Vec::new();
        for _ in 0..7 {
            icon = icon.next_custom();
            seen.push(icon);
        }
        assert_eq!(&seen[..6], &LabelIcon::CUSTOM);
        assert_eq!(seen[6], LabelIcon::Neutral);
    }

    /// Types `text` into `body` one character at a time, as a composer does.
    #[test]
    fn an_edit_starts_from_the_stored_label_and_never_reads_the_stored_body_as_a_prefix() {
        let labels = LabelSet::system();
        let mut body = String::from("nit:");
        let mut pick = LabelPick::for_edit("question", false, &labels);
        assert_eq!((pick.label(), pick.blocks(&labels)), ("question", false));
        // The space after a stored `nit:` is text: the body was there before the edit.
        type_into(&mut pick, &mut body, " the rest", &labels);
        assert_eq!((pick.label(), body.as_str()), ("question", "nit: the rest"));

        // Emptied by hand, a typed prefix picks its label as when writing.
        body.clear();
        pick.edited(&body, &labels);
        type_into(&mut pick, &mut body, "change (blocking): ", &labels);
        assert_eq!(
            (pick.label(), pick.blocks(&labels), body.as_str()),
            ("change", true, "")
        );

        // A stored decoration is kept.
        let pick = LabelPick::for_edit("blocker", false, &labels);
        assert_eq!((pick.label(), pick.blocks(&labels)), ("blocker", false));
    }

    #[test]
    fn blocking_toggles_until_another_label_is_picked() {
        let labels = LabelSet::system();
        let mut pick = LabelPick::default();
        assert!(!pick.blocks(&labels));
        pick.toggle_blocking(&labels);
        assert!(pick.blocks(&labels));
        pick.toggle_blocking(&labels);
        assert_eq!(pick, LabelPick::default());

        pick.select("blocker");
        pick.toggle_blocking(&labels);
        assert!(!pick.blocks(&labels));
        pick.cycle(&labels);
        assert_eq!((pick.label(), pick.blocks(&labels)), ("change", false));
    }

    fn type_into(pick: &mut LabelPick, body: &mut String, text: &str, labels: &LabelSet) {
        for ch in text.chars() {
            body.push(ch);
            if pick.edited(body, labels) {
                body.clear();
            }
        }
    }

    #[test]
    fn a_typed_prefix_picks_its_label_when_the_space_after_the_colon_is_typed() {
        let labels = LabelSet::with_custom([custom("praise", LabelIcon::Star, false)]);
        let mut pick = LabelPick::default();
        let mut body = String::new();
        type_into(&mut pick, &mut body, "nit:", &labels);
        assert_eq!((pick.label(), body.as_str()), ("comment", "nit:"));
        type_into(&mut pick, &mut body, " trailing space", &labels);
        assert_eq!((pick.label(), body.as_str()), ("nit", "trailing space"));
        assert!(!pick.blocks(&labels));

        let mut pick = LabelPick::default();
        let mut body = String::new();
        type_into(&mut pick, &mut body, "praise (blocking): ", &labels);
        assert_eq!((pick.label(), body.as_str()), ("praise", ""));
        assert!(pick.blocks(&labels));

        // A decoration belongs to the label it was typed with.
        pick.cycle(&labels);
        assert_eq!(pick.label(), "blocker");
        assert!(pick.blocks(&labels));
        pick.cycle(&labels);
        assert!(!pick.blocks(&labels));
    }

    #[test]
    fn text_that_is_not_a_known_prefix_at_the_start_stays_text() {
        let labels = LabelSet::system();
        for text in [
            "note: unknown label",
            "Nit: capital letter",
            "see https://example.com",
            "fix this nit: later",
            " nit: leading space",
            "change (security): unknown decoration",
        ] {
            let mut pick = LabelPick::default();
            let mut body = String::new();
            type_into(&mut pick, &mut body, text, &labels);
            assert_eq!((pick.label(), body.as_str()), ("comment", text), "{text}");
        }
    }

    #[test]
    fn a_prefix_left_over_after_deleting_the_rest_is_not_read_again() {
        let labels = LabelSet::system();
        let mut pick = LabelPick::default();
        let mut body = String::new();
        type_into(&mut pick, &mut body, "nit: x", &labels);
        assert_eq!((pick.label(), body.as_str()), ("nit", "x"));
        pick.select("question");
        // The body is `nit: x` again, typed as a whole after the label was picked by hand.
        body = "nit: x".to_string();
        assert!(!pick.edited(&body, &labels));
        body.pop();
        assert!(!pick.edited(&body, &labels));
        assert_eq!((pick.label(), body.as_str()), ("question", "nit: "));
    }

    #[test]
    fn a_paste_into_an_empty_body_takes_its_prefix_and_elsewhere_stays_as_it_is() {
        let labels = LabelSet::system();
        let mut pick = LabelPick::default();
        assert_eq!(
            pick.pasted("", "blocker (non-blocking): Avoid unwrap", &labels),
            Some("Avoid unwrap")
        );
        assert_eq!(pick.label(), "blocker");
        assert!(!pick.blocks(&labels));

        let mut pick = LabelPick::default();
        assert_eq!(pick.pasted("Some text ", "nit: x", &labels), None);
        assert_eq!(pick.pasted("", "praise: x", &labels), None);
        assert_eq!(pick.pasted("", "Note: x", &labels), None);
        assert_eq!(pick.label(), "comment");
    }

    #[test]
    fn a_prefix_counts_only_when_the_space_after_its_colon_is_what_was_typed() {
        let labels = LabelSet::system();
        // Each body is the field after one edit, wherever the caret was.
        let edits = |bodies: &[&str]| {
            let mut pick = LabelPick::default();
            let picked = bodies.iter().any(|body| pick.edited(body, &labels));
            (picked, pick.label().to_string())
        };
        // `nit:x`, a space typed before the `x`, the `x` deleted, then a second space.
        assert_eq!(
            edits(&[
                "n", "ni", "nit", "nit:", "nit:x", "nit: x", "nit: ", "nit:  "
            ]),
            (false, "comment".to_string())
        );
        // `ni: `, then the `t` typed in the middle.
        assert_eq!(
            edits(&["n", "ni", "ni:", "ni: ", "nit: "]),
            (false, "comment".to_string())
        );
        // A pasted `nit:` and a typed space.
        assert_eq!(edits(&["nit:", "nit: "]), (true, "nit".to_string()));
    }
}
