//! Frontend-neutral Settings form for issue links, shared by `glintdiff-tui` and
//! `glintdiff-gui`: the reviewer's patterns for all repositories, the ones for the repository
//! under review, and the ones its host has.
//!
//! The form lists every pattern as a row with where it comes from and whether it counts
//! ([`crate::issue_links`] decides that), holds the draft of the pattern being added or edited,
//! and validates it with the rules of [`crate::autolinks`]. Both Settings panels show the same
//! rows, labels and messages, and neither validates a pattern or decides what a change writes.
//!
//! The patterns of the reviewer are kept in two places, named by [`PatternScope`]:
//!
//! - for all repositories in `[issue_links]` of `config.toml`. An action changes the
//!   [`IssueLinksConfig`] it is handed in place ([`Outcome::Settings`]), so it is part of the
//!   Settings like any other setting and there with no repository open;
//! - for one repository in its `.git/glintdiff.db`. An action gives back a [`PatternChange`]
//!   ([`Outcome::Store`]) that is written when it is made: Save, Cancel and the reset actions
//!   leave these patterns alone.
//!
//! The patterns of the host are read by a sync and cannot be changed here. Nothing here asks a
//! host.

use crate::ReviewWorkspace;
use crate::autolinks::{self, Autolink, Replaced, Upsert};
use crate::comment_time::Clock;
use crate::config::AppConfig;
use crate::error::{CoreError, Result};
use crate::issue_links::{HostSide, IssueLinks, IssueLinksConfig, PatternSource, Standing};
use crate::store::ReviewStore;
use crate::visible_text::one_line;

/// Name of the section in a sidebar or heading.
pub const SECTION_LABEL: &str = "Issue links";
/// Name of the section where room is short, such as a tab bar.
pub const SECTION_SHORT_LABEL: &str = "Links";
/// Words a settings search finds the section and its rows by.
pub const SEARCH_TERMS: &str = "issue links tracker patterns autolink autolinks references jira \
     key prefix url template numeric alphanumeric all repositories repository host github";
/// What a pattern is, as two sentences.
pub const ABOUT: [&str; 2] = [
    "A key prefix followed by a reference, such as PROJ-1234, becomes a link.",
    "References are found in the branch name, commit messages and the pull request, and name \
     the issue a review belongs to.",
];
/// Which pattern counts when several have the same prefix.
pub const ORDER: &str = "For the same prefix, the pattern you made for the repository counts \
     first, then its host's, then the one for all repositories.";
/// Heading of the patterns for all repositories.
pub const ALL_HEADING: &str = "All repositories";
/// What the patterns for all repositories are.
pub const ALL_ABOUT: &str = "These make links in every repository you open.";
/// Shown in place of the rows when there are no patterns for all repositories.
pub const ALL_EMPTY: &str = "No patterns for all repositories yet.";
/// Label of the switch for the patterns of the host.
pub const FROM_HOST_LABEL: &str = "Use the patterns of the repository's host";
/// What the switch does.
pub const FROM_HOST_HINT: &str =
    "a sync also reads the link patterns set up for the repository on its host";
/// The same as sentences, for a frontend with room for them.
pub const FROM_HOST_ABOUT: &str = "A sync also reads the link patterns set up for the \
     repository on its host. Opening a repository or this page asks no host.";
/// Said at the switch while the settings could not be read, for a frontend that does not say so
/// on every page.
pub const SETTINGS_UNREAD: &str =
    "The settings could not be read. This may be switched off there, so no host is asked.";
/// What the patterns of the repository are.
pub const REPOSITORY_ABOUT: &str =
    "These make links in this repository only. A change here is stored at once.";
/// How a change to them differs from one to a setting, for a frontend that saves those.
pub const APPLIES_AT_ONCE: &str = "These make links in this repository only. They are stored at \
     once: Save, Cancel and the resets leave them alone.";
/// Shown in place of the rows when the reviewer has made none for this repository.
pub const EMPTY: &str = "You have made no patterns for this repository yet.";
/// Shown in place of the repository's patterns while none is open.
pub const NO_REPOSITORY: &str = "No repository is open. Patterns for one repository, and the \
     ones its host has, show here while it is open.";
/// Label of the action that starts a new pattern.
pub const ADD_LABEL: &str = "Add pattern";
/// What the reset actions say of the patterns they leave alone.
pub const RESET_NOTE: &str =
    "The patterns of the repository are not reset from here; remove them one at a time.";
/// Said where a removal is asked for, because it is the one change here that loses something.
pub const REMOVE_WARNING: &str = "A removal is stored at once and Cancel does not bring it back.";
/// The same for a frontend whose settings all apply at once.
pub const REMOVED_AT_ONCE: &str = "It is removed at once.";
/// What a revert action says on a pattern of the repository.
pub const REVERT_NOTE: &str = "The patterns of the repository have no saved value to go back \
     to: a change here is stored at once.";
/// What cancelling Settings says when patterns were changed while it was open.
pub const CANCEL_NOTE: &str =
    "Patterns of the repository changed here were already stored and stay.";

/// Where a pattern of the reviewer's applies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PatternScope {
    /// Kept in `config.toml`.
    #[default]
    AllRepositories,
    /// The repository under review: kept in its review database.
    Repository,
}

impl PatternScope {
    pub fn source(self) -> PatternSource {
        match self {
            Self::AllRepositories => PatternSource::AllRepositories,
            Self::Repository => PatternSource::Repository,
        }
    }

    /// Where the patterns of a source are changed; `None` for the ones of the host.
    pub fn of(source: PatternSource) -> Option<Self> {
        match source {
            PatternSource::AllRepositories => Some(Self::AllRepositories),
            PatternSource::Repository => Some(Self::Repository),
            PatternSource::Host => None,
        }
    }

    /// Stable identifier used in element keys.
    pub fn key(self) -> &'static str {
        match self {
            Self::AllRepositories => "all",
            Self::Repository => "repository",
        }
    }
}

/// The reference a pattern's example is shown with.
const EXAMPLE_REFERENCE: &str = "123";

/// One part of a pattern, as a row of the add and edit form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PatternField {
    Prefix,
    Template,
    Reference,
}

/// Display metadata for a [`PatternField`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldInfo {
    pub label: &'static str,
    /// Short explanation shown next to the field.
    pub hint: &'static str,
    /// Example value shown while the field is empty.
    pub placeholder: &'static str,
}

impl PatternField {
    /// The two fields that take text.
    pub const TEXT_FIELDS: [Self; 2] = [Self::Prefix, Self::Template];

    /// Stable identifier used in element keys.
    pub fn key(self) -> &'static str {
        match self {
            Self::Prefix => "prefix",
            Self::Template => "template",
            Self::Reference => "reference",
        }
    }

    pub fn info(self) -> FieldInfo {
        let (label, hint, placeholder) = match self {
            Self::Prefix => (
                "Key prefix",
                "what a reference starts with: 1 to 32 characters, no spaces",
                "PROJ-",
            ),
            Self::Template => (
                "URL template",
                "an http(s) address with <num> where the reference goes",
                "https://jira.example.com/browse/PROJ-<num>",
            ),
            Self::Reference => (
                "Reference",
                "Numeric matches digits only; Alphanumeric matches letters too",
                "",
            ),
        };
        FieldInfo {
            label,
            hint,
            placeholder,
        }
    }
}

/// The two kinds of reference, in display order: index 0 is numeric, index 1 alphanumeric.
pub const REFERENCE_KINDS: [&str; 2] = ["Numeric", "Alphanumeric"];

/// Name of a pattern's kind of reference.
pub fn reference_label(is_alphanumeric: bool) -> &'static str {
    REFERENCE_KINDS[usize::from(is_alphanumeric)]
}

/// Which row: the source of the pattern, its place there and its prefix. An action finds the
/// pattern by both, because the patterns can have been changed since the row was drawn.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PatternId {
    pub source: PatternSource,
    pub index: usize,
    pub prefix: String,
}

/// One pattern as a row of the section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternRow {
    pub id: PatternId,
    pub link: Autolink,
    pub standing: Standing,
    /// Why it makes no link here, as a sentence; `None` when it does.
    pub why_not: Option<String>,
    /// The host it comes from, "GitHub"; `None` for one of the reviewer's own.
    pub from_host: Option<String>,
}

impl PatternRow {
    pub fn reference_label(&self) -> &'static str {
        reference_label(self.link.is_alphanumeric)
    }

    /// Whether it can be edited and removed: the patterns of the host are changed there.
    pub fn can_edit(&self) -> bool {
        self.from_host.is_none()
    }

    /// Whether it fails validation, which is a mistake, unlike one that is not used because
    /// another one counts.
    pub fn is_invalid(&self) -> bool {
        matches!(self.standing, Standing::Invalid(_))
    }

    /// The prefix as it can be shown: what cannot be seen in it is written out, since a host
    /// or a file can have put it there.
    pub fn shown_prefix(&self) -> String {
        match self.link.key_prefix.trim() {
            "" => format!("entry {}", self.id.index + 1),
            prefix => one_line(prefix),
        }
    }

    /// The template as it can be shown.
    pub fn shown_template(&self) -> String {
        one_line(&self.link.url_template)
    }

    /// A reference this pattern matches and the address it links to; `None` for a pattern
    /// that is not valid.
    pub fn example(&self) -> Option<(String, String)> {
        (!self.is_invalid()).then(|| example(&self.link))
    }
}

fn example(link: &Autolink) -> (String, String) {
    (
        one_line(&format!("{}{EXAMPLE_REFERENCE}", link.key_prefix)),
        one_line(&link.url_for(EXAMPLE_REFERENCE)),
    )
}

/// The pattern being added or edited.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatternDraft {
    pub prefix: String,
    pub template: String,
    /// Whether the reference may hold letters. A new pattern starts numeric, as
    /// `glintdiff autolink add` does.
    pub alphanumeric: bool,
    /// Where the pattern applies.
    pub scope: PatternScope,
    /// The pattern being edited, as its row showed it; `None` while adding a new one.
    pub editing: Option<PatternId>,
}

impl PatternDraft {
    /// Whether nothing has been typed.
    pub fn is_blank(&self) -> bool {
        self.prefix.trim().is_empty() && self.template.trim().is_empty()
    }

    /// Text of a field; the name of the kind for [`PatternField::Reference`].
    pub fn value(&self, field: PatternField) -> &str {
        match field {
            PatternField::Prefix => &self.prefix,
            PatternField::Template => &self.template,
            PatternField::Reference => reference_label(self.alphanumeric),
        }
    }

    /// Sets a text field. [`PatternField::Reference`] is not text and is left as it is.
    pub fn set_value(&mut self, field: PatternField, value: &str) {
        match field {
            PatternField::Prefix => self.prefix = value.to_string(),
            PatternField::Template => self.template = value.to_string(),
            PatternField::Reference => {}
        }
    }

    /// The draft as a pattern, without surrounding whitespace.
    pub fn link(&self) -> Autolink {
        Autolink {
            key_prefix: self.prefix.trim().to_string(),
            url_template: self.template.trim().to_string(),
            is_alphanumeric: self.alphanumeric,
        }
    }
}

/// A change to the patterns of the repository that the form has checked and that can be written. Every
/// change is applied to the row as it is stored at that moment, never to the copy the form
/// shows, because another process may have changed the patterns since the form read them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatternChange {
    /// Store `link`, replacing the pattern with the same prefix (ignoring case). `replaces` is
    /// the pattern this is an edit of, as the form showed it. When the edit changed the
    /// prefix, that pattern is removed in the same step, unless someone else changed it in
    /// the meantime: then it is kept and the message says so.
    Store {
        link: Autolink,
        replaces: Option<Autolink>,
    },
    /// Make the stored pattern numeric or alphanumeric, leaving its template as it is stored.
    SetReference { prefix: String, alphanumeric: bool },
    /// Remove the stored pattern with this prefix.
    Remove { prefix: String },
}

/// What applying a change did.
struct Applied {
    message: String,
    /// Whether the stored patterns are different now.
    changed: bool,
    /// The pattern a removal took out of the store, as it was stored.
    removed: Option<Autolink>,
}

impl Applied {
    fn new(message: String, changed: bool) -> Self {
        Self {
            message,
            changed,
            removed: None,
        }
    }
}

impl PatternChange {
    /// Writes the change to the review database and says what happened.
    pub fn apply(&self, store: &ReviewStore) -> Result<String> {
        self.run(store).map(|applied| applied.message)
    }

    fn run(&self, store: &ReviewStore) -> Result<Applied> {
        match self {
            Self::Store { link, replaces } => {
                let renamed = replaces
                    .as_ref()
                    .filter(|old| !old.key_prefix.eq_ignore_ascii_case(&link.key_prefix));
                let (outcome, replaced) = match renamed {
                    Some(old) => {
                        let (outcome, replaced) = store.rename_autolink(old, link)?;
                        (outcome, Some((one_line(&old.key_prefix), replaced)))
                    }
                    None => (store.upsert_autolink(link)?, None),
                };
                let shown = describe(link);
                let stored = match outcome {
                    Upsert::Added => format!("Added pattern {shown}."),
                    Upsert::Updated => format!("Updated pattern {shown}."),
                    Upsert::Unchanged => {
                        format!("Pattern {} is already stored like this.", link.key_prefix)
                    }
                };
                let message = match &replaced {
                    None => stored,
                    Some((old, Replaced::Removed)) if outcome == Upsert::Added => {
                        format!("Changed pattern {old} to {shown}.")
                    }
                    Some((old, Replaced::Removed)) => format!("{stored} Removed pattern {old}."),
                    Some((old, Replaced::AlreadyGone)) => {
                        format!("{stored} Pattern {old} had already been removed.")
                    }
                    Some((old, Replaced::Kept)) => format!(
                        "{stored} Pattern {old} was changed elsewhere in the meantime and is kept."
                    ),
                };
                let changed = outcome != Upsert::Unchanged
                    || matches!(&replaced, Some((_, Replaced::Removed)));
                Ok(Applied::new(message, changed))
            }
            Self::SetReference {
                prefix,
                alphanumeric,
            } => {
                let kind = reference_label(*alphanumeric).to_lowercase();
                match store.set_autolink_alphanumeric(prefix, *alphanumeric)? {
                    Some((link, Upsert::Unchanged)) => Ok(Applied::new(
                        format!(
                            "Pattern {} already matches {kind} references.",
                            link.key_prefix
                        ),
                        false,
                    )),
                    Some((link, _)) => Ok(Applied::new(
                        format!("Pattern {} now matches {kind} references.", link.key_prefix),
                        true,
                    )),
                    None => Err(CoreError::NotFound(format!(
                        "no pattern with the prefix {prefix} is stored any more"
                    ))),
                }
            }
            Self::Remove { prefix } => Ok(match store.take_autolink(prefix)? {
                Some(link) => Applied {
                    message: format!("Removed pattern {}.", describe(&link)),
                    changed: true,
                    removed: Some(link),
                },
                None => Applied::new(
                    format!("Pattern {} was already removed.", one_line(prefix)),
                    false,
                ),
            }),
        }
    }
}

/// A pattern in one line: `PROJ- → https://jira.example.com/browse/PROJ-<num> (numeric)`.
fn describe(link: &Autolink) -> String {
    format!(
        "{} → {} ({})",
        one_line(&link.key_prefix),
        one_line(&link.url_template),
        reference_label(link.is_alphanumeric).to_lowercase()
    )
}

/// How the last action ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    /// The patterns are different now.
    Changed,
    /// Nothing went wrong and nothing changed, which is no success to announce.
    Unchanged,
    Failed,
}

/// What the last action did, shown with the patterns it was about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternNotice {
    pub scope: PatternScope,
    pub text: String,
    pub kind: NoticeKind,
}

impl PatternNotice {
    pub fn is_error(&self) -> bool {
        self.kind == NoticeKind::Failed
    }
}

/// What an action came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It was about the patterns for all repositories: the [`IssueLinksConfig`] it was handed
    /// is what the settings are to say now.
    Settings,
    /// To be written to the review database of the repository ([`PatternForm::commit`]).
    Store(PatternChange),
    /// Nothing is to be done; the notice says why.
    Refused,
}

/// The section's state: the patterns of the repository and its host as they were read last, the
/// draft and the outcome of the last action. The patterns for all repositories are the
/// settings' and are handed in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatternForm {
    /// The repository under review, `acme/app` or the name of its folder; `None` while none is
    /// open.
    pub repository: Option<String>,
    own: Vec<Autolink>,
    host: HostSide,
    pub draft: PatternDraft,
    /// The draft as it was put into the form, before the reviewer changed it.
    opened: PatternDraft,
    /// What the last change did, or why it was refused.
    pub notice: Option<PatternNotice>,
    /// Whether a change made through this form altered the patterns of the repository.
    /// Cancelling Settings does not take those back, and says so.
    pub changed: bool,
}

impl PatternForm {
    /// Reads the patterns of the repository under review and what a sync read from its host.
    /// Reads its review database and Git configuration and no network; never called while a
    /// frame is drawn.
    pub fn load(workspace: &ReviewWorkspace, config: &AppConfig) -> Self {
        let mut form = Self::default();
        form.reload(workspace, config);
        form
    }

    /// Reads them again, after a change made here or anywhere else, keeping the draft and the
    /// notice.
    pub fn reload(&mut self, workspace: &ReviewWorkspace, config: &AppConfig) {
        // The setting can be switched while the form shows, so it is asked in `rows`.
        let read = IssueLinksConfig::default();
        let host = config.github.host.as_deref();
        match workspace.issue_links(&read, host) {
            Ok(links) => self.set_repository(
                workspace.pattern_repository_name(host),
                links.repository,
                links.host,
            ),
            Err(e) => {
                self.repository = Some(workspace.pattern_repository_name(host));
                self.fail(
                    PatternScope::Repository,
                    format!("Could not read the stored patterns: {}", plain(&e)),
                );
            }
        }
    }

    /// Shows these as the patterns of `repository` and its host. An edit of a pattern that is
    /// no longer stored carries on as a new pattern.
    pub fn set_repository(&mut self, repository: String, own: Vec<Autolink>, host: HostSide) {
        self.repository = Some(repository);
        self.own = own;
        self.host = host;
        if let Some(editing) = &self.draft.editing
            && editing.source == PatternSource::Repository
            && self.own_pattern(&editing.prefix).is_none()
        {
            self.draft.editing = None;
        }
    }

    /// Another repository is shown, or none: what is known of this one is dropped, and what is
    /// being written stays.
    pub fn leave_repository(&mut self) {
        self.repository = None;
        self.own = Vec::new();
        self.host = HostSide::default();
        self.changed = false;
    }

    /// Heading of the patterns of the host: "From GitHub", once one has answered.
    pub fn host_heading(&self) -> String {
        format!("From {}", self.host.host_name())
    }

    /// Every pattern, valid or not: the repository's, its host's and the ones of `all`.
    pub fn rows(&self, all: &IssueLinksConfig) -> Vec<PatternRow> {
        let host_name = self.host.host_name();
        self.links(all)
            .listed()
            .into_iter()
            .map(|pattern| PatternRow {
                why_not: pattern.why_not(host_name),
                from_host: (pattern.source == PatternSource::Host).then(|| host_name.to_string()),
                id: PatternId {
                    source: pattern.source,
                    index: pattern.index,
                    prefix: pattern.link.key_prefix.clone(),
                },
                link: pattern.link,
                standing: pattern.standing,
            })
            .collect()
    }

    /// The rows of one source.
    pub fn rows_of(&self, all: &IssueLinksConfig, source: PatternSource) -> Vec<PatternRow> {
        let mut rows = self.rows(all);
        rows.retain(|row| row.id.source == source);
        rows
    }

    /// The patterns [`Self::rows`] lists.
    pub fn links(&self, all: &IssueLinksConfig) -> IssueLinks {
        IssueLinks {
            repository: self.own.clone(),
            host: self.host.clone(),
            all: all.clone(),
        }
    }

    /// Whether [`Self::links`] still gives `links`, for a frontend that keeps the rows.
    pub fn still_has(&self, links: &IssueLinks, all: &IssueLinksConfig) -> bool {
        self.own == links.repository && self.host == links.host && *all == links.all
    }

    /// What there is to say about the patterns of the host: when they were read, or why there
    /// are none.
    pub fn host_status(&self, all: &IssueLinksConfig, clock: &Clock) -> String {
        let left_out = all.host_left_out();
        left_out.as_ref().unwrap_or(&self.host).status(clock)
    }

    fn own_pattern(&self, prefix: &str) -> Option<&Autolink> {
        self.own
            .iter()
            .find(|link| link.key_prefix.eq_ignore_ascii_case(prefix))
    }

    /// The pattern a row was drawn for, as it is now, with its place; `None` when it is gone,
    /// or one of the host's.
    fn find(&self, all: &IssueLinksConfig, id: &PatternId) -> Option<(usize, Autolink)> {
        match id.source {
            PatternSource::Host => None,
            PatternSource::Repository => {
                let own = self.own_pattern(&id.prefix)?;
                Some((id.index, own.clone()))
            }
            PatternSource::AllRepositories => {
                let entries = all.read();
                let at = entries
                    .get(id.index)
                    .is_some_and(|(link, _)| link.key_prefix == id.prefix)
                    .then_some(id.index)
                    .or_else(|| all.position(&id.prefix))?;
                Some((at, entries[at].0.clone()))
            }
        }
    }

    /// Starts a new, empty pattern.
    pub fn begin_add(&mut self, scope: PatternScope) {
        self.open_draft(PatternDraft {
            scope,
            ..PatternDraft::default()
        });
    }

    /// Loads a pattern into the draft for editing; false when it is gone or the host's.
    pub fn begin_edit(&mut self, all: &IssueLinksConfig, id: &PatternId) -> bool {
        let (Some((index, link)), Some(scope)) = (self.find(all, id), PatternScope::of(id.source))
        else {
            return false;
        };
        self.open_draft(PatternDraft {
            prefix: link.key_prefix.clone(),
            template: link.url_template,
            alphanumeric: link.is_alphanumeric,
            scope,
            editing: Some(PatternId {
                source: id.source,
                index,
                prefix: link.key_prefix,
            }),
        });
        true
    }

    /// Whether the draft is an edit of the pattern of this row.
    pub fn is_editing(&self, id: &PatternId) -> bool {
        self.draft.editing.as_ref() == Some(id)
    }

    /// Drops what was typed. No pattern changes.
    pub fn clear_draft(&mut self) {
        self.begin_add(self.draft.scope);
    }

    fn open_draft(&mut self, draft: PatternDraft) {
        self.opened = draft.clone();
        self.draft = draft;
    }

    /// Whether the draft holds something that would be lost with the form: a pattern that is
    /// being added, or one opened for editing that was changed or is not stored any more.
    pub fn draft_is_unsaved(&self) -> bool {
        let shown = |draft: &PatternDraft| {
            let draft = draft.clone();
            (
                draft.prefix,
                draft.template,
                draft.alphanumeric,
                draft.editing.is_some(),
            )
        };
        !self.draft.is_blank() && shown(&self.draft) != shown(&self.opened)
    }

    /// Where the patterns of a scope apply, as a reader names it: `all repositories`, or the
    /// repository.
    pub fn applies_to(&self, scope: PatternScope) -> &str {
        match scope {
            PatternScope::AllRepositories => "all repositories",
            PatternScope::Repository => self.repository.as_deref().unwrap_or("this repository"),
        }
    }

    /// Heading of the draft: which pattern is added or edited, and where it applies.
    pub fn draft_title(&self) -> String {
        let place = self.applies_to(self.draft.scope);
        match &self.draft.editing {
            Some(edited) => format!("Edit pattern {} for {place}", one_line(&edited.prefix)),
            None => format!("Add a pattern for {place}"),
        }
    }

    /// Label of the action that stores the draft.
    pub fn submit_label(&self) -> &'static str {
        if self.draft.editing.is_some() {
            "Update Pattern"
        } else {
            "Add Pattern"
        }
    }

    /// Why one text field of the draft cannot be stored as it is; `None` when it is fine.
    pub fn field_problem(&self, field: PatternField) -> Option<String> {
        let link = self.draft.link();
        match field {
            PatternField::Prefix => autolinks::prefix_problem(&link.key_prefix),
            PatternField::Template => autolinks::template_problem(&link.url_template),
            PatternField::Reference => None,
        }
        .map(sentence)
    }

    /// Why the draft cannot be stored; `None` when it can, and while nothing is typed.
    pub fn draft_problem(&self) -> Option<String> {
        if self.draft.is_blank() {
            return None;
        }
        autolinks::problem(&self.draft.link()).map(sentence)
    }

    /// What the draft makes of a reference, as a pattern's row shows it; `None` while it
    /// cannot be stored.
    pub fn draft_example(&self) -> Option<(String, String)> {
        let link = self.draft.link();
        autolinks::is_valid(&link).then(|| example(&link))
    }

    /// Says when storing the draft would replace another pattern that applies to the same: the
    /// one whose prefix it has, ignoring case, unless that is the pattern being edited.
    pub fn draft_note(&self, all: &IssueLinksConfig) -> Option<String> {
        let prefix = self.draft.prefix.trim();
        let own = |other: &str| {
            let editing = self.draft.editing.as_ref();
            editing.is_some_and(|editing| editing.prefix.eq_ignore_ascii_case(other))
        };
        let other = match self.draft.scope {
            PatternScope::Repository => self.own_pattern(prefix)?.clone(),
            PatternScope::AllRepositories => {
                let at = all.position(prefix)?;
                all.read().swap_remove(at).0
            }
        };
        (!own(&other.key_prefix)).then(|| {
            format!(
                "This replaces the stored pattern {} → {}.",
                one_line(&other.key_prefix),
                one_line(&other.url_template)
            )
        })
    }

    /// Stores the draft: in `all`, or as the change to write to the repository's database.
    pub fn submit(&mut self, all: &mut IssueLinksConfig) -> Outcome {
        let scope = self.draft.scope;
        if self.draft.is_blank() {
            return self.refuse(scope, "Enter a key prefix and a URL template first.".into());
        }
        let link = self.draft.link();
        if let Some(problem) = autolinks::problem(&link) {
            return self.refuse(scope, sentence(problem));
        }
        // The pattern the edit started from, as it is now.
        let editing = self.draft.editing.clone();
        let edited = editing.as_ref().and_then(|id| self.find(all, id));
        if scope == PatternScope::Repository {
            return Outcome::Store(PatternChange::Store {
                link,
                replaces: edited.map(|(_, link)| link),
            });
        }
        let before = all.clone();
        let stored = match &edited {
            Some((at, _)) => all.replace(*at, &link).map(|()| Upsert::Updated),
            None => all.store(&link),
        };
        let shown = describe(&link);
        let message = match (stored, edited) {
            (Err(e), _) => {
                return self.refuse(scope, format!("Nothing was changed: {}", plain(&e)));
            }
            _ if *all == before => {
                format!("Pattern {} is already stored like this.", link.key_prefix)
            }
            (_, Some((_, old))) if !old.key_prefix.eq_ignore_ascii_case(&link.key_prefix) => {
                format!("Changed pattern {} to {shown}.", one_line(&old.key_prefix))
            }
            (Ok(Upsert::Added), _) => format!("Added pattern {shown}."),
            _ => format!("Updated pattern {shown}."),
        };
        self.clear_draft();
        self.done(scope, message, *all != before);
        Outcome::Settings
    }

    /// Makes a pattern numeric or alphanumeric. One that is ignored has to be edited into a
    /// valid one first.
    pub fn set_reference(
        &mut self,
        all: &mut IssueLinksConfig,
        id: &PatternId,
        alphanumeric: bool,
    ) -> Outcome {
        let (Some((at, mut link)), Some(scope)) = (self.find(all, id), PatternScope::of(id.source))
        else {
            return self.refuse_edit(id);
        };
        // An entry of the settings can also be wrong in a way its pattern does not show.
        let problem = match scope {
            PatternScope::Repository => autolinks::problem(&link),
            PatternScope::AllRepositories => all.read().swap_remove(at).1,
        };
        if let Some(problem) = problem {
            return self.refuse(
                scope,
                format!(
                    "Pattern {} is ignored ({problem}). Edit it before changing its reference.",
                    one_line(&link.key_prefix)
                ),
            );
        }
        if scope == PatternScope::Repository {
            return Outcome::Store(PatternChange::SetReference {
                prefix: link.key_prefix,
                alphanumeric,
            });
        }
        let kind = reference_label(alphanumeric).to_lowercase();
        let changed = link.is_alphanumeric != alphanumeric;
        link.is_alphanumeric = alphanumeric;
        if changed && let Err(e) = all.set_at(at, &link) {
            return self.refuse(scope, format!("Nothing was changed: {}", plain(&e)));
        }
        let now = if changed { "now" } else { "already" };
        self.done(
            scope,
            format!(
                "Pattern {} {now} matches {kind} references.",
                link.key_prefix
            ),
            changed,
        );
        Outcome::Settings
    }

    /// Removes a pattern. A removal from the repository cannot be cancelled afterwards, so a
    /// frontend asks [`Self::remove_question`] before it writes the change.
    pub fn remove(&mut self, all: &mut IssueLinksConfig, id: &PatternId) -> Outcome {
        let Some((at, link)) = self.find(all, id) else {
            return self.refuse_edit(id);
        };
        if id.source == PatternSource::Repository {
            return Outcome::Store(PatternChange::Remove {
                prefix: link.key_prefix,
            });
        }
        all.remove_at(at);
        if self.draft.editing.as_ref().is_some_and(|editing| {
            editing.source == PatternSource::AllRepositories && self.find(all, editing).is_none()
        }) {
            self.draft.editing = None;
        }
        self.done(
            PatternScope::AllRepositories,
            format!("Removed pattern {}.", describe(&link)),
            true,
        );
        Outcome::Settings
    }

    /// What a frontend asks before it removes a pattern of the repository; `None` for any
    /// other: a change to the settings can be taken back there.
    pub fn remove_question(&self, id: &PatternId) -> Option<String> {
        if id.source != PatternSource::Repository {
            return None;
        }
        self.own_pattern(&id.prefix)
            .map(|link| format!("Remove pattern {}?", describe(link)))
    }

    /// Writes `change` to the review database, reads the rows again and keeps what happened as
    /// the notice. A draft that was stored is cleared. A pattern that was removed is put in the
    /// draft when the draft is empty, so that adding it again undoes the removal. Returns
    /// whether the stored patterns changed, in which case the review's links have to be read
    /// again.
    pub fn commit(&mut self, store: &ReviewStore, change: &PatternChange) -> bool {
        let scope = PatternScope::Repository;
        let changed = match change.run(store) {
            Ok(applied) => {
                if matches!(change, PatternChange::Store { link, .. } if *link == self.draft.link())
                    && self.draft.scope == scope
                {
                    self.clear_draft();
                }
                let mut message = applied.message;
                if let Some(link) = applied.removed {
                    if self.draft.is_blank() {
                        self.draft = PatternDraft {
                            prefix: link.key_prefix,
                            template: link.url_template,
                            alphanumeric: link.is_alphanumeric,
                            scope,
                            editing: None,
                        };
                        message.push_str(" It is kept in the add form: add it again to undo.");
                    } else {
                        message.push_str(" Add it again to undo.");
                    }
                }
                self.done(scope, message, applied.changed);
                applied.changed
            }
            Err(e) => {
                self.fail(scope, format!("Nothing was changed: {}", plain(&e)));
                false
            }
        };
        self.changed |= changed;
        match store.list_autolinks() {
            Ok(own) => {
                let name = self.applies_to(scope).to_string();
                let host = std::mem::take(&mut self.host);
                self.set_repository(name, own, host);
            }
            Err(e) => self.fail(scope, format!("Could not read the stored patterns: {e}")),
        }
        changed
    }

    /// Shows why an action was refused.
    pub fn fail(&mut self, scope: PatternScope, text: String) {
        self.notice = Some(PatternNotice {
            scope,
            text,
            kind: NoticeKind::Failed,
        });
    }

    /// The notice, when it is about the patterns of this scope.
    pub fn notice_of(&self, scope: PatternScope) -> Option<&PatternNotice> {
        self.notice.as_ref().filter(|notice| notice.scope == scope)
    }

    fn done(&mut self, scope: PatternScope, text: String, changed: bool) {
        let kind = if changed {
            NoticeKind::Changed
        } else {
            NoticeKind::Unchanged
        };
        self.notice = Some(PatternNotice { scope, text, kind });
    }

    fn refuse(&mut self, scope: PatternScope, text: String) -> Outcome {
        self.fail(scope, text);
        Outcome::Refused
    }

    /// Says why the pattern of this row cannot be changed: it is gone, or the host's.
    pub fn refuse_edit(&mut self, id: &PatternId) -> Outcome {
        let prefix = one_line(&id.prefix);
        match PatternScope::of(id.source) {
            Some(scope) => self.refuse(scope, format!("Pattern {prefix} is not there any more.")),
            None => {
                let host = self.host.host_name().to_string();
                self.refuse(
                    PatternScope::Repository,
                    format!(
                        "Pattern {prefix} is set up on {host} and is changed there. Add one \
                         with the same prefix here to use that instead."
                    ),
                )
            }
        }
    }
}

/// An error's message without the name of its kind in front, which says nothing to the user
/// of a form.
fn plain(error: &CoreError) -> String {
    match error {
        CoreError::Config(message)
        | CoreError::Provider(message)
        | CoreError::NotFound(message)
        | CoreError::InvalidOperation(message) => message.clone(),
        other => other.to_string(),
    }
}

/// A validation message as a sentence of its own.
fn sentence(message: String) -> String {
    let mut chars = message.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
        None => message,
    }
}

/// The patterns the headless scenes of both apps draw: some of every source, two that are not
/// used because of another one, and one that cannot be used.
#[doc(hidden)]
pub mod sample {
    use super::*;
    use crate::autolinks::link;
    use crate::issue_links::HostPatterns;

    const REPOSITORY: &str = "acme/widgets";

    pub fn config() -> IssueLinksConfig {
        let mut config = IssueLinksConfig::default();
        for (prefix, template) in [
            ("PROJ-", "https://jira.example.com/browse/PROJ-<num>"),
            ("OPS-", "https://jira.example.com/browse/OPS-<num>"),
        ] {
            let _ = config.store(&link(prefix, template, false));
        }
        let mut wrong = toml::Table::new();
        wrong.insert("key_prefix".into(), "OLD-".into());
        wrong.insert("url_template".into(), "ftp://old.example.com/<num>".into());
        config.patterns.push(wrong.into());
        config
    }

    pub fn form(host: HostSide) -> PatternForm {
        let mut form = PatternForm::default();
        let own = link("TICKET-", "https://tickets.example.com/t/<num>", true);
        form.set_repository(REPOSITORY.into(), vec![own], host);
        form
    }

    /// What a sync read an hour ago.
    pub fn read(clock: &Clock) -> HostSide {
        HostSide::Read(HostPatterns {
            host_name: "GitHub".into(),
            repository: REPOSITORY.into(),
            links: vec![
                link("DOC-", "https://docs.example.com/<num>", false),
                link("PROJ-", "https://tracker.example.com/PROJ-<num>", false),
                link("TICKET-", "https://tracker.example.com/t/<num>", true),
            ],
            read_at: Some(clock.now() - chrono::Duration::hours(1)),
            ..HostPatterns::default()
        })
    }

    /// The answer to an account without admin access.
    pub fn not_shown() -> HostSide {
        HostSide::Read(HostPatterns {
            host_name: "GitHub".into(),
            repository: REPOSITORY.into(),
            not_shown: Some(format!(
                "{}.",
                crate::providers::github::NoAutolinks::NotAdmin.reason(REPOSITORY)
            )),
            ..HostPatterns::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autolinks::link;

    const JIRA: &str = "https://jira.example.com/browse/PROJ-<num>";

    fn store_with(links: &[Autolink]) -> ReviewStore {
        let store = ReviewStore::open_in_memory().unwrap();
        for link in links {
            store.upsert_autolink(link).unwrap();
        }
        store
    }

    fn typed(form: &mut PatternForm, prefix: &str, template: &str) {
        form.draft.set_value(PatternField::Prefix, prefix);
        form.draft.set_value(PatternField::Template, template);
    }

    /// Settings without patterns for all repositories.
    fn none() -> IssueLinksConfig {
        IssueLinksConfig::default()
    }

    fn own(prefix: &str) -> PatternId {
        PatternId {
            source: PatternSource::Repository,
            index: 0,
            prefix: prefix.to_string(),
        }
    }

    fn reload(form: &mut PatternForm, store: &ReviewStore) {
        let own = store.list_autolinks().unwrap();
        form.set_repository("acme/app".to_string(), own, form.host.clone());
    }

    /// The form over the patterns of a repository, with one for it being added.
    fn load(store: &ReviewStore) -> PatternForm {
        let mut form = PatternForm::default();
        form.begin_add(PatternScope::Repository);
        reload(&mut form, store);
        form
    }

    fn rows(form: &PatternForm) -> Vec<PatternRow> {
        form.rows_of(&none(), PatternSource::Repository)
    }

    fn row(form: &PatternForm, prefix: &str) -> PatternRow {
        let mut rows = rows(form).into_iter();
        rows.find(|row| row.link.key_prefix.eq_ignore_ascii_case(prefix))
            .unwrap()
    }

    /// The change an action on a pattern of the repository gives back.
    #[track_caller]
    fn to_store(outcome: Outcome) -> PatternChange {
        match outcome {
            Outcome::Store(change) => change,
            other => panic!("not a change to store: {other:?}"),
        }
    }

    /// Does what is refused and gives the reason.
    #[track_caller]
    fn refused(form: &mut PatternForm, act: impl FnOnce(&mut PatternForm) -> Outcome) -> String {
        assert_eq!(act(form), Outcome::Refused);
        let (text, is_error) = notice(form);
        assert!(is_error);
        text.to_string()
    }

    fn notice(form: &PatternForm) -> (&str, bool) {
        let notice = form.notice.as_ref().expect("a notice");
        (notice.text.as_str(), notice.is_error())
    }

    #[test]
    fn a_pattern_opened_for_editing_is_unsaved_only_once_it_is_changed() {
        let stored = link("PROJ-", JIRA, false);
        let mut form = load(&store_with(std::slice::from_ref(&stored)));
        assert!(!form.draft_is_unsaved());
        assert!(form.begin_edit(&none(), &own("PROJ-")));
        assert!(!form.draft_is_unsaved());
        reload(&mut form, &store_with(&[stored]));
        assert!(!form.draft_is_unsaved());
        form.draft.alphanumeric = true;
        assert!(form.draft_is_unsaved());
        form.draft.alphanumeric = false;
        // Removed elsewhere meanwhile: the form holds the only copy.
        reload(&mut form, &store_with(&[]));
        assert!(form.draft_is_unsaved());
        form.clear_draft();
        assert!(!form.draft_is_unsaved());
        form.draft.prefix = "OPS-".to_string();
        assert!(form.draft_is_unsaved());
    }

    #[test]
    fn rows_list_every_stored_pattern_and_say_why_one_is_ignored() {
        let store = store_with(&[link("ZED-", "https://z.example.com/<num>", true)]);
        store.upsert_autolink(&link("PROJ-", JIRA, false)).unwrap();
        // A row written past validation, as plain SQL could.
        store
            .raw_insert_autolink_for_tests("BAD-", "ftp://x.example.com/<num>", true)
            .unwrap();

        let form = load(&store);
        let prefixes: Vec<String> = rows(&form).into_iter().map(|r| r.link.key_prefix).collect();
        assert_eq!(prefixes, ["BAD-", "PROJ-", "ZED-"]);

        let bad = row(&form, "bad-");
        assert_eq!(
            bad.why_not.as_deref(),
            Some("Ignored: the URL template must be an absolute http or https URL.")
        );
        assert_eq!(bad.example(), None);

        let proj = row(&form, "PROJ-");
        assert_eq!(proj.why_not, None);
        assert_eq!(proj.reference_label(), "Numeric");
        assert_eq!(
            proj.example(),
            Some((
                "PROJ-123".to_string(),
                "https://jira.example.com/browse/PROJ-123".to_string()
            ))
        );
        assert_eq!(row(&form, "ZED-").reference_label(), "Alphanumeric");
        assert!(form.notice.is_none());
    }

    #[test]
    fn a_draft_is_validated_before_anything_is_stored() {
        let store = store_with(&[]);
        let mut form = load(&store);

        // Nothing typed: no complaint yet, and nothing to submit.
        assert_eq!(form.draft_problem(), None);
        assert_eq!(
            refused(&mut form, |f| f.submit(&mut none())),
            "Enter a key prefix and a URL template first."
        );

        for (prefix, template, problem) in [
            (
                "PROJ-",
                "",
                "The URL template must be an absolute http or https URL.",
            ),
            (
                "PROJ-",
                "ftp://jira.example.com/<num>",
                "The URL template must be an absolute http or https URL.",
            ),
            (
                "PROJ-",
                "https://jira.example.com/browse",
                "The URL template must contain <num>.",
            ),
            (
                "PROJ-",
                "https://<num>.example.com/",
                "<num> must not be part of the host.",
            ),
            (
                "CO RE-",
                JIRA,
                "The key prefix must not contain whitespace.",
            ),
            ("", JIRA, "The key prefix must be 1 to 32 characters."),
        ] {
            typed(&mut form, prefix, template);
            assert_eq!(form.draft_problem().as_deref(), Some(problem));
            assert_eq!(refused(&mut form, |f| f.submit(&mut none())), problem);
        }
        // Each field can say what is wrong with it alone.
        typed(&mut form, "CO RE-", JIRA);
        assert!(form.field_problem(PatternField::Prefix).is_some());
        assert_eq!(form.field_problem(PatternField::Template), None);
        assert_eq!(form.field_problem(PatternField::Reference), None);
        assert!(store.list_autolinks().unwrap().is_empty());

        // Surrounding whitespace is not part of the pattern.
        typed(&mut form, "  PROJ- ", &format!(" {JIRA}  "));
        assert_eq!(form.draft_problem(), None);
        assert_eq!(
            to_store(form.submit(&mut none())),
            PatternChange::Store {
                link: link("PROJ-", JIRA, false),
                replaces: None
            }
        );

        // An edit names the pattern it started from, as it was read.
        let stored = store_with(&[link("PROJ-", JIRA, false)]);
        let mut form = load(&stored);
        assert!(form.begin_edit(&none(), &own("proj-")));
        form.draft.set_value(PatternField::Prefix, "PLAT-");
        assert_eq!(
            to_store(form.submit(&mut none())),
            PatternChange::Store {
                link: link("PLAT-", JIRA, false),
                replaces: Some(link("PROJ-", JIRA, false))
            }
        );
    }

    #[test]
    fn a_pattern_is_added_edited_and_removed() {
        let store = store_with(&[]);
        let mut form = load(&store);
        assert_eq!(form.draft_title(), "Add a pattern for acme/app");
        assert_eq!(form.submit_label(), "Add Pattern");
        assert!(!form.changed);

        // Add.
        typed(&mut form, "PROJ-", JIRA);
        let change = to_store(form.submit(&mut none()));
        assert!(form.commit(&store, &change));
        assert_eq!(
            notice(&form),
            (
                "Added pattern PROJ- → https://jira.example.com/browse/PROJ-<num> (numeric).",
                false
            )
        );
        assert!(form.changed);
        assert!(form.draft.is_blank(), "a stored draft is cleared");
        assert_eq!(
            store.list_autolinks().unwrap(),
            [link("PROJ-", JIRA, false)]
        );
        assert_eq!(rows(&form).len(), 1);

        // Edit the template, keeping the prefix.
        assert!(form.begin_edit(&none(), &own("proj-")));
        assert_eq!(form.draft_title(), "Edit pattern PROJ- for acme/app");
        assert_eq!(form.submit_label(), "Update Pattern");
        assert_eq!(
            form.draft_note(&none()),
            None,
            "an edit does not replace itself"
        );
        let moved = "https://tracker.example.com/PROJ-<num>";
        form.draft.set_value(PatternField::Template, moved);
        let change = to_store(form.submit(&mut none()));
        assert!(form.commit(&store, &change));
        assert!(notice(&form).0.starts_with("Updated pattern PROJ- → "));
        assert_eq!(
            store.list_autolinks().unwrap(),
            [link("PROJ-", moved, false)]
        );

        // Edit the prefix: the pattern moves, it is not copied.
        assert!(form.begin_edit(&none(), &own("PROJ-")));
        form.draft.set_value(PatternField::Prefix, "PLAT-");
        let change = to_store(form.submit(&mut none()));
        assert!(form.commit(&store, &change));
        assert!(
            notice(&form)
                .0
                .starts_with("Changed pattern PROJ- to PLAT- → ")
        );
        assert_eq!(
            store.list_autolinks().unwrap(),
            [link("PLAT-", moved, false)]
        );

        // Numeric or alphanumeric is one step on the stored pattern.
        let change = to_store(form.set_reference(&mut none(), &own("plat-"), true));
        assert_eq!(
            change,
            PatternChange::SetReference {
                prefix: "PLAT-".into(),
                alphanumeric: true
            }
        );
        assert!(form.commit(&store, &change));
        assert_eq!(
            notice(&form),
            ("Pattern PLAT- now matches alphanumeric references.", false)
        );
        assert_eq!(
            store.list_autolinks().unwrap(),
            [link("PLAT-", moved, true)]
        );
        assert_eq!(rows(&form)[0].reference_label(), "Alphanumeric");

        // Storing the same again says so and reports no change.
        assert!(!form.commit(&store, &change));
        assert_eq!(
            notice(&form),
            (
                "Pattern PLAT- already matches alphanumeric references.",
                false
            )
        );
        let same = PatternChange::Store {
            link: link("PLAT-", moved, true),
            replaces: None,
        };
        assert!(!form.commit(&store, &same));
        assert_eq!(
            notice(&form),
            ("Pattern PLAT- is already stored like this.", false)
        );
    }

    #[test]
    fn a_removed_pattern_is_named_in_full_and_can_be_added_again() {
        let ops = link("OPS-", "https://ops.example.com/t/<num>", true);
        let store = store_with(&[link("PROJ-", JIRA, false), ops.clone()]);
        let mut form = load(&store);

        // A frontend asks first, with the pattern in full.
        assert_eq!(
            form.remove_question(&own("ops-")).as_deref(),
            Some("Remove pattern OPS- → https://ops.example.com/t/<num> (alphanumeric)?")
        );
        let change = to_store(form.remove(&mut none(), &own("ops-")));
        assert_eq!(
            change,
            PatternChange::Remove {
                prefix: "OPS-".into()
            }
        );
        assert!(form.commit(&store, &change));
        assert_eq!(
            notice(&form),
            (
                "Removed pattern OPS- → https://ops.example.com/t/<num> (alphanumeric). It is \
                 kept in the add form: add it again to undo.",
                false
            )
        );
        assert_eq!(
            store.list_autolinks().unwrap(),
            [link("PROJ-", JIRA, false)]
        );

        // The removed pattern is the draft: storing it brings back exactly what was removed.
        assert_eq!(form.draft.link(), ops);
        assert_eq!(form.draft.editing, None);
        let undo = to_store(form.submit(&mut none()));
        assert!(form.commit(&store, &undo));
        assert_eq!(
            store.list_autolinks().unwrap(),
            [ops.clone(), link("PROJ-", JIRA, false)]
        );
        assert!(form.draft.is_blank());

        // The message alone is enough too: prefix and template are in it as stored.
        let change = to_store(form.remove(&mut none(), &own("OPS-")));
        assert!(form.commit(&store, &change));
        let text = notice(&form).0.to_string();
        let (prefix, rest) = text
            .strip_prefix("Removed pattern ")
            .unwrap()
            .split_once(" → ")
            .unwrap();
        let template = rest.split_once(' ').unwrap().0;
        form.clear_draft();
        typed(&mut form, prefix, template);
        form.draft.alphanumeric = rest.contains("(alphanumeric)");
        let again = to_store(form.submit(&mut none()));
        assert!(form.commit(&store, &again));
        assert_eq!(store.list_autolinks().unwrap().first(), Some(&ops));

        // With something else typed, the draft is left alone and the message says how to undo.
        typed(&mut form, "NEW-", "https://new.example.com/<num>");
        let change = to_store(form.remove(&mut none(), &own("OPS-")));
        assert!(form.commit(&store, &change));
        assert!(
            notice(&form)
                .0
                .ends_with("(alphanumeric). Add it again to undo.")
        );
        assert_eq!(form.draft.prefix, "NEW-");

        // Nothing left to remove or edit under that prefix.
        refused(&mut form, |f| f.remove(&mut none(), &own("OPS-")));
        assert_eq!(form.remove_question(&own("OPS-")), None);
        assert!(!form.begin_edit(&none(), &own("OPS-")));
    }

    #[test]
    fn a_change_acts_on_the_stored_row_not_on_the_copy_the_form_shows() {
        let store = store_with(&[link("PROJ-", JIRA, false)]);
        let mut form = load(&store);

        // `glintdiff autolink add` in a terminal moves the template while the form is open.
        let moved = "https://tracker.example.com/PROJ-<num>";
        store.upsert_autolink(&link("PROJ-", moved, false)).unwrap();
        assert_eq!(rows(&form)[0].link.url_template, JIRA, "the form is stale");

        // Toggling writes only the kind of reference: the newer template survives.
        let change = to_store(form.set_reference(&mut none(), &own("PROJ-"), true));
        assert!(form.commit(&store, &change));
        assert_eq!(
            store.list_autolinks().unwrap(),
            [link("PROJ-", moved, true)]
        );
        assert_eq!(
            rows(&form)[0].link.url_template,
            moved,
            "rows are read again"
        );

        // Removing names what was stored, so adding it again restores the newer pattern.
        let newer = "https://newer.example.com/PROJ-<num>";
        store.upsert_autolink(&link("PROJ-", newer, true)).unwrap();
        let change = to_store(form.remove(&mut none(), &own("PROJ-")));
        assert!(form.commit(&store, &change));
        assert!(notice(&form).0.contains(newer), "{:?}", form.notice);
        assert_eq!(form.draft.link(), link("PROJ-", newer, true));

        // An edit that renames a pattern someone else changed in the meantime stores the new
        // one and keeps the changed one: nothing the form never showed is deleted.
        form.clear_draft();
        store.upsert_autolink(&link("PROJ-", JIRA, false)).unwrap();
        reload(&mut form, &store);
        assert!(form.begin_edit(&none(), &own("PROJ-")));
        form.draft.set_value(PatternField::Prefix, "PLAT-");
        let rename = to_store(form.submit(&mut none()));
        store.upsert_autolink(&link("PROJ-", moved, false)).unwrap();
        assert!(form.commit(&store, &rename));
        assert_eq!(
            notice(&form),
            (
                "Added pattern PLAT- → https://jira.example.com/browse/PROJ-<num> (numeric). \
                 Pattern PROJ- was changed elsewhere in the meantime and is kept.",
                false
            )
        );
        assert_eq!(
            store.list_autolinks().unwrap(),
            [link("PLAT-", JIRA, false), link("PROJ-", moved, false)]
        );

        // Renaming a pattern that was removed in the meantime stores the new one and says so.
        assert!(form.begin_edit(&none(), &own("PROJ-")));
        form.draft.set_value(PatternField::Prefix, "GONE-");
        let rename = to_store(form.submit(&mut none()));
        store.remove_autolink("PROJ-").unwrap();
        assert!(form.commit(&store, &rename));
        assert!(
            notice(&form)
                .0
                .ends_with("Pattern PROJ- had already been removed."),
            "{:?}",
            form.notice
        );
        for prefix in ["PLAT-", "GONE-"] {
            store.remove_autolink(prefix).unwrap();
        }
        reload(&mut form, &store);

        // A pattern removed elsewhere: toggling says so and writes nothing; removing is a no-op.
        form.clear_draft();
        store.upsert_autolink(&link("OPS-", JIRA, false)).unwrap();
        reload(&mut form, &store);
        store.remove_autolink("OPS-").unwrap();
        let change = to_store(form.set_reference(&mut none(), &own("OPS-"), true));
        assert!(!form.commit(&store, &change));
        assert_eq!(
            notice(&form),
            (
                "Nothing was changed: no pattern with the prefix OPS- is stored any more",
                true
            )
        );
        assert!(
            rows(&form).is_empty(),
            "rows are read again after a refusal too"
        );
        let gone = PatternChange::Remove {
            prefix: "OPS-".into(),
        };
        assert!(!form.commit(&store, &gone));
        assert_eq!(notice(&form), ("Pattern OPS- was already removed.", false));
        assert!(store.list_autolinks().unwrap().is_empty());
    }

    #[test]
    fn a_prefix_that_differs_only_in_case_replaces_the_stored_pattern() {
        let store = store_with(&[
            link("PROJ-", JIRA, false),
            link("OPS-", "https://ops.example.com/<num>", false),
        ]);
        let mut form = load(&store);

        // Adding `proj-` says which pattern it replaces, then replaces it: still two rows.
        let lower = "https://jira.example.com/browse/proj-<num>";
        typed(&mut form, "proj-", lower);
        assert_eq!(
            form.draft_note(&none()).as_deref(),
            Some(
                "This replaces the stored pattern PROJ- → https://jira.example.com/browse/PROJ-<num>."
            )
        );
        let change = to_store(form.submit(&mut none()));
        assert!(form.commit(&store, &change));
        assert!(notice(&form).0.starts_with("Updated pattern proj- → "));
        assert_eq!(
            store.list_autolinks().unwrap(),
            [
                link("OPS-", "https://ops.example.com/<num>", false),
                link("proj-", lower, false)
            ]
        );

        // An edit that only changes the case of its own prefix is an update, not a rename.
        assert!(form.begin_edit(&none(), &own("proj-")));
        form.draft.set_value(PatternField::Prefix, "Proj-");
        assert_eq!(form.draft_note(&none()), None);
        let change = to_store(form.submit(&mut none()));
        assert!(form.commit(&store, &change));
        assert!(notice(&form).0.starts_with("Updated pattern Proj- → "));
        assert_eq!(store.list_autolinks().unwrap().len(), 2);

        // Renaming onto another stored prefix replaces that one and leaves one row.
        assert!(form.begin_edit(&none(), &own("Proj-")));
        form.draft.set_value(PatternField::Prefix, "ops-");
        assert!(form.draft_note(&none()).unwrap().contains("OPS- → "));
        let change = to_store(form.submit(&mut none()));
        assert!(form.commit(&store, &change));
        assert_eq!(
            store.list_autolinks().unwrap(),
            [link("ops-", lower, false)]
        );
    }

    #[test]
    fn a_refused_change_writes_nothing_and_keeps_the_draft() {
        let store = store_with(&[link("PROJ-", JIRA, false)]);
        store
            .raw_insert_autolink_for_tests("BAD-", "ftp://x.example.com/<num>", true)
            .unwrap();
        let mut form = load(&store);
        let before = store.list_autolinks().unwrap();

        // An ignored pattern cannot be toggled; it has to be edited into a valid one.
        let ignored = refused(&mut form, |f| {
            f.set_reference(&mut none(), &own("BAD-"), false)
        });
        assert!(
            ignored.starts_with("Pattern BAD- is ignored (") && ignored.contains("Edit it"),
            "{ignored}"
        );
        refused(&mut form, |f| {
            f.set_reference(&mut none(), &own("NOPE-"), true)
        });
        // The store refuses it as well, whoever asks.
        let forced = PatternChange::SetReference {
            prefix: "BAD-".into(),
            alphanumeric: false,
        };
        assert!(!form.commit(&store, &forced));
        assert!(notice(&form).1);

        // A change that the store refuses is reported, and the draft stays for correction.
        typed(&mut form, "NEW-", "https://new.example.com/<num>");
        let invalid = PatternChange::Store {
            link: link("X", "ftp://x/<num>", true),
            replaces: None,
        };
        assert!(!form.commit(&store, &invalid));
        assert_eq!(
            notice(&form),
            (
                "Nothing was changed: autolink 'X': the URL template must be an absolute http \
                 or https URL",
                true
            )
        );
        assert_eq!(form.draft.prefix, "NEW-");
        assert_eq!(store.list_autolinks().unwrap(), before);
        assert!(!form.changed);

        // Editing the ignored row into a valid one brings it into use.
        assert!(form.begin_edit(&none(), &own("BAD-")));
        form.draft
            .set_value(PatternField::Template, "https://x.example.com/<num>");
        let change = to_store(form.submit(&mut none()));
        assert!(form.commit(&store, &change));
        assert_eq!(row(&form, "BAD-").why_not, None);
        assert!(form.changed);
    }

    #[test]
    fn rows_follow_the_store_and_an_edit_of_a_removed_pattern_becomes_an_add() {
        let store = store_with(&[link("PROJ-", JIRA, false)]);
        let mut form = load(&store);
        assert!(form.begin_edit(&none(), &own("PROJ-")));

        // `glintdiff autolink remove` in a terminal while the form is open.
        store.remove_autolink("PROJ-").unwrap();
        reload(&mut form, &store);
        assert!(rows(&form).is_empty());
        assert_eq!(form.draft.editing, None);
        assert_eq!(form.draft.prefix, "PROJ-", "what was typed is kept");
        assert_eq!(form.submit_label(), "Add Pattern");

        form.clear_draft();
        assert!(form.draft.is_blank());
    }

    fn everywhere(prefix: &str) -> PatternId {
        PatternId {
            source: PatternSource::AllRepositories,
            index: 0,
            prefix: prefix.to_string(),
        }
    }

    #[test]
    fn a_pattern_for_all_repositories_is_changed_in_the_settings_with_none_open() {
        let mut form = PatternForm::default();
        let mut all = none();
        form.begin_add(PatternScope::AllRepositories);
        assert_eq!(form.draft_title(), "Add a pattern for all repositories");
        typed(&mut form, "PROJ-", JIRA);
        assert_eq!(form.submit(&mut all), Outcome::Settings);
        assert!(notice(&form).0.starts_with("Added pattern PROJ- → "));
        assert!(form.draft.is_blank());
        assert!(!form.changed, "nothing of a repository was changed");

        assert_eq!(
            form.set_reference(&mut all, &everywhere("PROJ-"), true),
            Outcome::Settings
        );
        assert_eq!(all.read(), [(link("PROJ-", JIRA, true), None)]);

        // Another app put a pattern in front of it since the row was drawn.
        all.patterns.insert(0, {
            let mut other = none();
            other.store(&link("OPS-", JIRA, false)).unwrap();
            other.patterns.remove(0)
        });
        assert!(form.begin_edit(&all, &everywhere("PROJ-")));
        assert!(form.is_editing(&form.rows(&all)[1].id));
        form.draft.set_value(PatternField::Prefix, "PLAT-");
        assert_eq!(form.submit(&mut all), Outcome::Settings);
        assert!(
            notice(&form)
                .0
                .starts_with("Changed pattern PROJ- to PLAT- → ")
        );
        let prefixes = |all: &IssueLinksConfig| -> Vec<String> {
            all.read().into_iter().map(|(l, _)| l.key_prefix).collect()
        };
        assert_eq!(prefixes(&all), ["OPS-", "PLAT-"]);

        // It can be taken back in Settings, so nothing is asked.
        assert_eq!(form.remove_question(&everywhere("PLAT-")), None);
        assert_eq!(
            form.remove(&mut all, &everywhere("PLAT-")),
            Outcome::Settings
        );
        assert_eq!(prefixes(&all), ["OPS-"]);
        let gone = refused(&mut form, |f| f.remove(&mut all, &everywhere("PLAT-")));
        assert_eq!(gone, "Pattern PLAT- is not there any more.");
        typed(&mut form, "NEW-", "ftp://x/<num>");
        refused(&mut form, |f| f.submit(&mut all));
        assert_eq!(prefixes(&all), ["OPS-"]);
    }

    #[test]
    fn an_entry_that_cannot_be_used_is_edited_into_one_that_can() {
        let mut form = PatternForm::default();
        let mut all = none();
        all.patterns = vec![toml::Value::Table(toml::from_str("note = 1").unwrap())];
        let row = form.rows(&all).remove(0);
        assert_eq!(row.shown_prefix(), "entry 1");
        assert_eq!(
            row.why_not.as_deref(),
            Some("Ignored: it has no key_prefix.")
        );
        refused(&mut form, |f| f.set_reference(&mut all, &row.id, false));
        assert!(form.begin_edit(&all, &row.id));
        typed(&mut form, "PROJ-", JIRA);
        assert_eq!(form.submit(&mut all), Outcome::Settings);
        assert_eq!(all.patterns.len(), 1);
        assert_eq!(all.read()[0].1, None);
        assert_eq!(all.patterns[0]["note"].as_integer(), Some(1));
    }

    #[test]
    fn patterns_of_the_host_are_listed_with_its_name_and_not_changed_here() {
        use crate::issue_links::HostPatterns;
        let mut form = PatternForm::default();
        let host = HostSide::Read(HostPatterns {
            host_name: "GitHub".into(),
            repository: "acme/app".into(),
            links: vec![
                link("PROJ-", "https://host.example/<num>", false),
                // What cannot be seen is written out.
                link("A\u{202e}B-", "https://host.example/\u{200b}<num>", false),
            ],
            read_at: Some(chrono::Utc::now()),
            ..HostPatterns::default()
        });
        form.set_repository("acme/app".into(), Vec::new(), host);
        let mut all = none();
        all.store(&link("proj-", JIRA, false)).unwrap();

        let rows = form.rows(&all);
        assert_eq!(rows[0].from_host.as_deref(), Some("GitHub"));
        assert!(!rows[0].can_edit() && rows[2].can_edit());
        assert_eq!(rows[1].shown_prefix(), "A<U+202E>B-");
        assert_eq!(
            rows[1].shown_template(),
            "https://host.example/<U+200B><num>"
        );
        assert_eq!(
            rows[2].why_not.as_deref(),
            Some("Not used here: GitHub has a pattern with this prefix for this repository.")
        );
        assert_eq!(
            rows[1].why_not.as_deref(),
            Some(
                "Ignored: the key prefix must not contain invisible characters or ones that \
                 change the reading direction."
            )
        );
        let id = rows[0].id.clone();
        assert!(!form.begin_edit(&all, &id));
        assert!(refused(&mut form, |f| f.remove(&mut all, &id)).contains("set up on GitHub"));
        assert!(
            form.host_status(&all, &Clock::System)
                .contains("acme/app on GitHub")
        );

        // Switched off, none of them is listed and the page says so.
        all.from_host = false;
        assert_eq!(form.rows(&all).len(), 1);
        assert!(
            form.host_status(&all, &Clock::System)
                .contains("switched off")
        );
    }
}
