//! Frontend-neutral Settings form for the repository's issue tracker patterns (autolink
//! references), shared by `glintdiff-tui` and `glintdiff-gui`.
//!
//! The form lists the stored patterns as rows, holds the draft of the pattern being added or
//! edited, validates it with the rules of [`crate::autolinks`], and turns what the user does
//! into a [`PatternChange`] that is written to the review database. Both Settings panels show
//! the same rows, labels and messages, and neither validates a pattern or decides what a
//! change writes.
//!
//! Patterns are data of the repository, stored in `.git/glintdiff.db`, not preferences in
//! `config.toml`. The section is therefore outside the Settings draft
//! ([`crate::settings_changes::Section::tracks_changes`]): a change is written when it is
//! made, and Save, Cancel and the reset actions leave patterns alone.

use std::sync::mpsc;
use std::thread;

use crate::ReviewWorkspace;
use crate::autolinks::{self, Autolink, ImportStats, Replaced, Upsert};
use crate::config::AppConfig;
use crate::error::{CoreError, Result};
use crate::providers::github::GitHubRepoRef;
use crate::providers::github_repo_for_remote;
use crate::store::ReviewStore;

/// Name of the section in a sidebar or heading.
pub const SECTION_LABEL: &str = "Issue Tracker Patterns";
/// Name of the section where room is short, such as a tab bar.
pub const SECTION_SHORT_LABEL: &str = "Patterns";
/// Words a settings search finds the section and its rows by.
pub const SEARCH_TERMS: &str = "issue tracker patterns autolink autolinks references jira links \
     key prefix url template numeric alphanumeric import github repository";
/// What a pattern is, as two sentences.
pub const ABOUT: [&str; 2] = [
    "A key prefix followed by a reference, such as PROJ-1234, becomes a link.",
    "References are found in the branch name, commit messages and the pull request, and name \
     the issue a review belongs to.",
];
/// How a change here differs from one in every other section, for a frontend that saves those.
pub const APPLIES_AT_ONCE: &str =
    "A change here applies at once: Save, Cancel and the reset actions do not touch patterns.";
/// Shown in place of the rows when nothing is stored.
pub const EMPTY: &str = "No patterns are stored for this repository yet.";
/// Label of the action that starts a new pattern.
pub const ADD_LABEL: &str = "Add pattern";
/// What the import action does, and what GitHub calls what it reads.
pub const IMPORT_HINT: &str =
    "copies its autolink references, the patterns set up there; needs admin access";
/// Shown while the import runs.
pub const IMPORTING: &str = "Importing patterns from GitHub…";
/// What the reset actions say when asked to reset this section.
pub const RESET_NOTE: &str =
    "Issue tracker patterns are not reset from here; remove them one at a time.";
/// Said where a removal is asked for, because it is the one change here that loses something.
pub const REMOVE_WARNING: &str = "A removal is stored at once and Cancel does not bring it back.";
/// The same for a frontend whose settings all apply at once.
pub const REMOVED_AT_ONCE: &str = "It is removed at once.";
/// What a revert action says in this section.
pub const REVERT_NOTE: &str =
    "Issue tracker patterns have no saved value to go back to: a change here is stored at once.";
/// What cancelling Settings says when patterns were changed while it was open.
pub const CANCEL_NOTE: &str = "Issue tracker patterns changed here were already stored and stay.";

/// The repository the patterns are of, and where an import reads from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatternScope {
    /// `acme/app` when its remote is on GitHub, else the name of its folder.
    pub repository: String,
    /// The repository on GitHub an import reads from. `None` where there is none.
    pub github: Option<String>,
}

impl PatternScope {
    /// The scope of the repository under review. Reads its Git configuration and no network;
    /// never called while a frame is drawn.
    pub fn of(workspace: &ReviewWorkspace, config: &AppConfig) -> Self {
        let remote = workspace.autolink_import_remote().ok();
        Self::new(
            remote.as_deref(),
            workspace.context.repository_name(),
            config.github.host.as_deref(),
        )
    }

    fn new(remote: Option<&str>, folder: String, github_host: Option<&str>) -> Self {
        let github = remote
            .and_then(|remote| github_repo_for_remote(remote, github_host))
            .map(|repo| format!("{}/{}", repo.owner, repo.repo));
        Self {
            repository: github.clone().unwrap_or(folder),
            github,
        }
    }

    /// Says at the top of the section which repository it is about.
    pub fn note(&self) -> String {
        format!(
            "Only for {}: other repositories have patterns of their own.",
            self.repository
        )
    }

    /// Label of the import action, which says from where. `None` where there is none to offer.
    pub fn import_label(&self) -> Option<String> {
        let from = self.github.as_ref()?;
        Some(format!("Import from {from} on GitHub"))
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

/// One stored pattern as a row of the section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternRow {
    pub link: Autolink,
    /// Why the stored pattern fails validation and never produces a link; `None` when it is
    /// in use.
    pub problem: Option<String>,
}

impl PatternRow {
    fn new(link: Autolink) -> Self {
        Self {
            problem: autolinks::problem(&link),
            link,
        }
    }

    pub fn reference_label(&self) -> &'static str {
        reference_label(self.link.is_alphanumeric)
    }

    /// A reference this pattern matches and the address it links to; `None` for a pattern
    /// that is ignored.
    pub fn example(&self) -> Option<(String, String)> {
        self.problem.is_none().then(|| {
            (
                format!("{}{EXAMPLE_REFERENCE}", self.link.key_prefix),
                self.link.url_for(EXAMPLE_REFERENCE),
            )
        })
    }

    /// The line that says a stored pattern is ignored, and why.
    pub fn problem_line(&self) -> Option<String> {
        self.problem
            .as_ref()
            .map(|problem| format!("Ignored: {problem}"))
    }
}

/// The pattern being added or edited.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatternDraft {
    pub prefix: String,
    pub template: String,
    /// Whether the reference may hold letters. A new pattern starts numeric, as
    /// `glintdiff autolink add` does.
    pub alphanumeric: bool,
    /// Prefix of the stored pattern being edited; `None` while adding a new one.
    pub editing: Option<String>,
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

/// A change to the stored patterns that the form has checked and that can be written. Every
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
                        (outcome, Some((old.key_prefix.as_str(), replaced)))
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
                let message = match replaced {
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
                    || matches!(replaced, Some((_, Replaced::Removed)));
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
                None => Applied::new(format!("Pattern {prefix} was already removed."), false),
            }),
        }
    }
}

/// A pattern in one line: `PROJ- → https://jira.example.com/browse/PROJ-<num> (numeric)`.
fn describe(link: &Autolink) -> String {
    format!(
        "{} → {} ({})",
        link.key_prefix,
        link.url_template,
        reference_label(link.is_alphanumeric).to_lowercase()
    )
}

/// How the last action ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    /// The stored patterns are different now.
    Changed,
    /// Nothing went wrong and nothing changed, which is no success to announce.
    Unchanged,
    Failed,
}

/// What the last action did, shown in the section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternNotice {
    pub text: String,
    pub kind: NoticeKind,
}

impl PatternNotice {
    fn done(text: String, changed: bool) -> Self {
        let kind = if changed {
            NoticeKind::Changed
        } else {
            NoticeKind::Unchanged
        };
        Self { text, kind }
    }

    fn failed(text: String) -> Self {
        Self {
            text,
            kind: NoticeKind::Failed,
        }
    }

    pub fn is_error(&self) -> bool {
        self.kind == NoticeKind::Failed
    }
}

/// The section's state: the stored patterns, the draft and the outcome of the last action.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PatternForm {
    rows: Vec<PatternRow>,
    /// The repository the rows are of.
    pub scope: PatternScope,
    pub draft: PatternDraft,
    /// The draft as it was put into the form, before the reviewer changed it.
    opened: PatternDraft,
    /// What the last change or import did, or why it was refused.
    pub notice: Option<PatternNotice>,
    /// Whether an import from GitHub is running.
    pub importing: bool,
    /// Whether a change or an import made through this form altered the stored patterns.
    /// Cancelling Settings does not take those back, and says so.
    pub changed: bool,
}

impl PatternForm {
    /// A form over `stored`, the patterns as [`ReviewStore::list_autolinks`] returns them.
    pub fn new(stored: Vec<Autolink>) -> Self {
        let mut form = Self::default();
        form.set_rows(stored);
        form
    }

    /// Reads the stored patterns. Opening the section does this and nothing else: no network.
    pub fn load(store: &ReviewStore) -> Result<Self> {
        Ok(Self::new(store.list_autolinks()?))
    }

    /// Shows `stored` as the rows, keeping the draft and the notice. An edit of a pattern that
    /// is no longer stored carries on as a new pattern.
    pub fn set_rows(&mut self, stored: Vec<Autolink>) {
        self.rows = stored.into_iter().map(PatternRow::new).collect();
        if let Some(prefix) = &self.draft.editing
            && self.row(prefix).is_none()
        {
            self.draft.editing = None;
        }
    }

    /// Reads the rows again, after a change made here or anywhere else.
    pub fn reload(&mut self, store: &ReviewStore) {
        match store.list_autolinks() {
            Ok(stored) => self.set_rows(stored),
            Err(e) => self.fail(format!("Could not read the stored patterns: {e}")),
        }
    }

    /// The stored patterns, valid or not, sorted by prefix.
    pub fn rows(&self) -> &[PatternRow] {
        &self.rows
    }

    /// The stored pattern with this prefix, ignoring case.
    pub fn row(&self, prefix: &str) -> Option<&PatternRow> {
        self.rows
            .iter()
            .find(|row| row.link.key_prefix.eq_ignore_ascii_case(prefix))
    }

    /// Starts a new, empty pattern.
    pub fn begin_add(&mut self) {
        self.open_draft(PatternDraft::default());
    }

    /// Loads a stored pattern into the draft for editing; false when there is none.
    pub fn begin_edit(&mut self, prefix: &str) -> bool {
        let Some(row) = self.row(prefix) else {
            return false;
        };
        self.open_draft(PatternDraft {
            prefix: row.link.key_prefix.clone(),
            template: row.link.url_template.clone(),
            alphanumeric: row.link.is_alphanumeric,
            editing: Some(row.link.key_prefix.clone()),
        });
        true
    }

    /// Drops what was typed. Nothing stored changes.
    pub fn clear_draft(&mut self) {
        self.open_draft(PatternDraft::default());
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

    /// Heading of the draft: adding, or which pattern is edited.
    pub fn draft_title(&self) -> String {
        match &self.draft.editing {
            Some(prefix) => format!("Edit pattern {prefix}"),
            None => "Add a pattern".to_string(),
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

    /// What the draft makes of a reference, as a stored pattern's row shows it; `None` while it
    /// cannot be stored.
    pub fn draft_example(&self) -> Option<(String, String)> {
        PatternRow::new(self.draft.link()).example()
    }

    /// Says when storing the draft would replace another stored pattern: the one whose prefix
    /// it has, ignoring case, unless that is the pattern being edited.
    pub fn draft_note(&self) -> Option<String> {
        let prefix = self.draft.prefix.trim();
        let other = self.row(prefix)?;
        let own = self
            .draft
            .editing
            .as_deref()
            .is_some_and(|editing| editing.eq_ignore_ascii_case(&other.link.key_prefix));
        (!own).then(|| {
            format!(
                "This replaces the stored pattern {} → {}.",
                other.link.key_prefix, other.link.url_template
            )
        })
    }

    /// The draft as a change to store, or why it is refused. Nothing is written here.
    pub fn submit(&self) -> std::result::Result<PatternChange, String> {
        if self.draft.is_blank() {
            return Err("Enter a key prefix and a URL template first.".to_string());
        }
        let link = self.draft.link();
        match autolinks::problem(&link) {
            Some(problem) => Err(sentence(problem)),
            None => Ok(PatternChange::Store {
                link,
                // The pattern the edit started from, as it was last read.
                replaces: self
                    .draft
                    .editing
                    .as_deref()
                    .and_then(|prefix| self.row(prefix))
                    .map(|row| row.link.clone()),
            }),
        }
    }

    /// The change that makes a stored pattern numeric or alphanumeric, or why it is refused:
    /// a pattern that is ignored has to be edited into a valid one first.
    pub fn set_reference(
        &self,
        prefix: &str,
        alphanumeric: bool,
    ) -> std::result::Result<PatternChange, String> {
        let Some(row) = self.row(prefix) else {
            return Err(format!("No pattern with the prefix {prefix} is stored."));
        };
        if let Some(problem) = &row.problem {
            return Err(format!(
                "Pattern {} is ignored ({problem}). Edit it before changing its reference.",
                row.link.key_prefix
            ));
        }
        Ok(PatternChange::SetReference {
            prefix: row.link.key_prefix.clone(),
            alphanumeric,
        })
    }

    /// The change that removes a stored pattern; `None` when there is none with this prefix.
    /// Removing cannot be cancelled afterwards, so a frontend asks before it applies this.
    pub fn remove(&self, prefix: &str) -> Option<PatternChange> {
        self.row(prefix).map(|row| PatternChange::Remove {
            prefix: row.link.key_prefix.clone(),
        })
    }

    /// What a frontend asks before it removes a pattern; `None` when there is none with this
    /// prefix.
    pub fn remove_question(&self, prefix: &str) -> Option<String> {
        self.row(prefix)
            .map(|row| format!("Remove pattern {}?", describe(&row.link)))
    }

    /// Writes `change`, reads the rows again and keeps what happened as the notice. A draft
    /// that was stored is cleared. A pattern that was removed is put in the draft when the
    /// draft is empty, so that adding it again undoes the removal. Returns whether the stored
    /// patterns changed, in which case the review's links have to be read again.
    pub fn commit(&mut self, store: &ReviewStore, change: &PatternChange) -> bool {
        let changed = match change.run(store) {
            Ok(applied) => {
                if matches!(change, PatternChange::Store { link, .. } if *link == self.draft.link())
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
                            editing: None,
                        };
                        message.push_str(" It is kept in the add form: add it again to undo.");
                    } else {
                        message.push_str(" Add it again to undo.");
                    }
                }
                self.notice = Some(PatternNotice::done(message, applied.changed));
                applied.changed
            }
            Err(e) => {
                self.fail(format!("Nothing was changed: {}", plain(&e)));
                false
            }
        };
        self.changed |= changed;
        self.reload(store);
        changed
    }

    /// Shows why an action was refused.
    pub fn fail(&mut self, message: String) {
        self.notice = Some(PatternNotice::failed(message));
    }

    /// Marks the import as running. False when one already is: there is nothing to start.
    pub fn begin_import(&mut self) -> bool {
        if self.importing {
            return false;
        }
        self.importing = true;
        self.notice = None;
        true
    }

    /// Ends the import with what it did (`Ok`) or why it failed (`Err`), both as
    /// [`import_from_github`] and [`store_imported`] return them. Returns whether the stored
    /// patterns changed; the caller then reads the rows and the review's links again.
    pub fn finish_import(&mut self, outcome: std::result::Result<ImportReport, String>) -> bool {
        self.importing = false;
        let (notice, changed) = match outcome {
            Ok(report) => (
                PatternNotice::done(report.message, report.changed),
                report.changed,
            ),
            Err(message) => (PatternNotice::failed(message), false),
        };
        self.notice = Some(notice);
        self.changed |= changed;
        changed
    }
}

/// What an import did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportReport {
    /// What happened, as a sentence for the user.
    pub message: String,
    /// Whether the stored patterns are different now. An import of patterns that were all
    /// stored already, or from a repository that has none, changes nothing.
    pub changed: bool,
}

/// Copies the autolink references of the repository's GitHub remote into the store, keeping
/// stored patterns with other prefixes, and says what happened. This is a network request:
/// run it off the UI thread, and only when the user asks for the import.
pub fn import_from_github(
    workspace: &ReviewWorkspace,
    config: &AppConfig,
) -> std::result::Result<ImportReport, String> {
    workspace
        .import_github_autolinks(config, false)
        .map(|(repo, links, stats)| import_report(&repo, links.len(), &stats))
        .map_err(|e| import_failure(&e))
}

/// Stores what a [`PatternFetch`] read, keeping stored patterns with other prefixes, and says
/// what happened. Reads no network.
pub fn store_imported(
    store: &ReviewStore,
    fetched: Result<(GitHubRepoRef, Vec<Autolink>)>,
) -> std::result::Result<ImportReport, String> {
    fetched
        .and_then(|(repo, links)| {
            let stats = store.import_autolinks(&links, false)?;
            Ok(import_report(&repo, links.len(), &stats))
        })
        .map_err(|e| import_failure(&e))
}

fn import_report(repo: &GitHubRepoRef, count: usize, stats: &ImportStats) -> ImportReport {
    let name = format!("{}/{}", repo.owner, repo.repo);
    let message = if count == 0 {
        format!("{name} has no autolink references on GitHub, so nothing was imported.")
    } else {
        format!(
            "Imported {count} {} from {name} on GitHub: {} added, {} updated, {} unchanged.",
            if count == 1 { "pattern" } else { "patterns" },
            stats.added,
            stats.updated,
            stats.unchanged
        )
    };
    ImportReport {
        message,
        changed: stats.added + stats.updated + stats.removed > 0,
    }
}

/// Why nothing was imported, for a form that can add patterns itself: the advice an error
/// gives for the command line is left out.
fn import_failure(error: &CoreError) -> String {
    match error {
        CoreError::AutolinkImport { reason, .. } => {
            format!("Nothing was imported: {reason}. Patterns can be added here by hand.")
        }
        other => format!("Nothing was imported: {}", plain(other)),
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

/// Reads a GitHub repository's autolink references: the signature of
/// [`crate::providers::fetch_github_autolinks`], which is what an import uses.
pub type FetchPatterns = fn(&str, &AppConfig) -> Result<(GitHubRepoRef, Vec<Autolink>)>;

/// The network half of an import, on a background thread, for a frontend that has no worker
/// thread of its own: the UI stays responsive, polls for the result and hands it to
/// [`store_imported`].
pub struct PatternFetch {
    result: mpsc::Receiver<Result<(GitHubRepoRef, Vec<Autolink>)>>,
}

impl PatternFetch {
    /// Starts reading the autolink references of the repository `remote_url` names. `fetch`
    /// is [`crate::providers::fetch_github_autolinks`] outside tests.
    pub fn start(remote_url: &str, config: &AppConfig, fetch: FetchPatterns) -> Self {
        let (tx, result) = mpsc::channel();
        let (remote_url, config) = (remote_url.to_string(), config.clone());
        thread::Builder::new()
            .name("glintdiff-import-patterns".to_string())
            .spawn(move || {
                let _ = tx.send(fetch(&remote_url, &config));
            })
            .expect("spawn the pattern import thread");
        Self { result }
    }

    /// What was read, once it is there; `None` while the request is still running.
    pub fn poll(&self) -> Option<Result<(GitHubRepoRef, Vec<Autolink>)>> {
        match self.result.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err(CoreError::Provider(
                "the import stopped unexpectedly; try again".to_string(),
            ))),
        }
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

    fn notice(form: &PatternForm) -> (&str, bool) {
        let notice = form.notice.as_ref().expect("a notice");
        (notice.text.as_str(), notice.is_error())
    }

    #[test]
    fn a_pattern_opened_for_editing_is_unsaved_only_once_it_is_changed() {
        let stored = link("PROJ-", JIRA, false);
        let mut form = PatternForm::new(vec![stored.clone()]);
        assert!(!form.draft_is_unsaved());
        assert!(form.begin_edit("PROJ-"));
        assert!(!form.draft_is_unsaved());
        form.set_rows(vec![stored]);
        assert!(!form.draft_is_unsaved());
        form.draft.alphanumeric = true;
        assert!(form.draft_is_unsaved());
        form.draft.alphanumeric = false;
        // Removed elsewhere meanwhile: the form holds the only copy.
        form.set_rows(Vec::new());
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

        let form = PatternForm::load(&store).unwrap();
        let prefixes: Vec<&str> = form
            .rows()
            .iter()
            .map(|r| r.link.key_prefix.as_str())
            .collect();
        assert_eq!(prefixes, ["BAD-", "PROJ-", "ZED-"]);

        let bad = form.row("bad-").unwrap();
        assert_eq!(
            bad.problem_line().as_deref(),
            Some("Ignored: the URL template must be an absolute http or https URL")
        );
        assert_eq!(bad.example(), None);

        let proj = form.row("PROJ-").unwrap();
        assert_eq!(proj.problem, None);
        assert_eq!(proj.reference_label(), "Numeric");
        assert_eq!(
            proj.example(),
            Some((
                "PROJ-123".to_string(),
                "https://jira.example.com/browse/PROJ-123".to_string()
            ))
        );
        assert_eq!(form.row("ZED-").unwrap().reference_label(), "Alphanumeric");
        assert!(form.notice.is_none() && !form.importing);
    }

    #[test]
    fn a_draft_is_validated_before_anything_is_stored() {
        let store = store_with(&[]);
        let mut form = PatternForm::load(&store).unwrap();

        // Nothing typed: no complaint yet, and nothing to submit.
        assert_eq!(form.draft_problem(), None);
        assert_eq!(
            form.submit().unwrap_err(),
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
            assert_eq!(form.submit().unwrap_err(), problem);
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
            form.submit().unwrap(),
            PatternChange::Store {
                link: link("PROJ-", JIRA, false),
                replaces: None
            }
        );

        // An edit names the pattern it started from, as it was read.
        let stored = store_with(&[link("PROJ-", JIRA, false)]);
        let mut form = PatternForm::load(&stored).unwrap();
        assert!(form.begin_edit("proj-"));
        form.draft.set_value(PatternField::Prefix, "PLAT-");
        assert_eq!(
            form.submit().unwrap(),
            PatternChange::Store {
                link: link("PLAT-", JIRA, false),
                replaces: Some(link("PROJ-", JIRA, false))
            }
        );
    }

    #[test]
    fn a_pattern_is_added_edited_and_removed() {
        let store = store_with(&[]);
        let mut form = PatternForm::load(&store).unwrap();
        assert_eq!(form.draft_title(), "Add a pattern");
        assert_eq!(form.submit_label(), "Add Pattern");
        assert!(!form.changed);

        // Add.
        typed(&mut form, "PROJ-", JIRA);
        let change = form.submit().unwrap();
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
        assert_eq!(form.rows().len(), 1);

        // Edit the template, keeping the prefix.
        assert!(form.begin_edit("proj-"));
        assert_eq!(form.draft_title(), "Edit pattern PROJ-");
        assert_eq!(form.submit_label(), "Update Pattern");
        assert_eq!(form.draft_note(), None, "an edit does not replace itself");
        let moved = "https://tracker.example.com/PROJ-<num>";
        form.draft.set_value(PatternField::Template, moved);
        let change = form.submit().unwrap();
        assert!(form.commit(&store, &change));
        assert!(notice(&form).0.starts_with("Updated pattern PROJ- → "));
        assert_eq!(
            store.list_autolinks().unwrap(),
            [link("PROJ-", moved, false)]
        );

        // Edit the prefix: the pattern moves, it is not copied.
        assert!(form.begin_edit("PROJ-"));
        form.draft.set_value(PatternField::Prefix, "PLAT-");
        let change = form.submit().unwrap();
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
        let change = form.set_reference("plat-", true).unwrap();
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
        assert_eq!(form.rows()[0].reference_label(), "Alphanumeric");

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
        let mut form = PatternForm::load(&store).unwrap();

        // A frontend asks first, with the pattern in full.
        assert_eq!(
            form.remove_question("ops-").as_deref(),
            Some("Remove pattern OPS- → https://ops.example.com/t/<num> (alphanumeric)?")
        );
        let change = form.remove("ops-").unwrap();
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
        let undo = form.submit().unwrap();
        assert!(form.commit(&store, &undo));
        assert_eq!(
            store.list_autolinks().unwrap(),
            [ops.clone(), link("PROJ-", JIRA, false)]
        );
        assert!(form.draft.is_blank());

        // The message alone is enough too: prefix and template are in it as stored.
        let change = form.remove("OPS-").unwrap();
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
        let again = form.submit().unwrap();
        assert!(form.commit(&store, &again));
        assert_eq!(store.list_autolinks().unwrap().first(), Some(&ops));

        // With something else typed, the draft is left alone and the message says how to undo.
        typed(&mut form, "NEW-", "https://new.example.com/<num>");
        let change = form.remove("OPS-").unwrap();
        assert!(form.commit(&store, &change));
        assert!(
            notice(&form)
                .0
                .ends_with("(alphanumeric). Add it again to undo.")
        );
        assert_eq!(form.draft.prefix, "NEW-");

        // Nothing left to remove or edit under that prefix.
        assert_eq!(form.remove("OPS-"), None);
        assert_eq!(form.remove_question("OPS-"), None);
        assert!(!form.begin_edit("OPS-"));
    }

    #[test]
    fn a_change_acts_on_the_stored_row_not_on_the_copy_the_form_shows() {
        let store = store_with(&[link("PROJ-", JIRA, false)]);
        let mut form = PatternForm::load(&store).unwrap();

        // `glintdiff autolink add` in a terminal moves the template while the form is open.
        let moved = "https://tracker.example.com/PROJ-<num>";
        store.upsert_autolink(&link("PROJ-", moved, false)).unwrap();
        assert_eq!(form.rows()[0].link.url_template, JIRA, "the form is stale");

        // Toggling writes only the kind of reference: the newer template survives.
        let change = form.set_reference("PROJ-", true).unwrap();
        assert!(form.commit(&store, &change));
        assert_eq!(
            store.list_autolinks().unwrap(),
            [link("PROJ-", moved, true)]
        );
        assert_eq!(
            form.rows()[0].link.url_template,
            moved,
            "rows are read again"
        );

        // Removing names what was stored, so adding it again restores the newer pattern.
        let newer = "https://newer.example.com/PROJ-<num>";
        store.upsert_autolink(&link("PROJ-", newer, true)).unwrap();
        let change = form.remove("PROJ-").unwrap();
        assert!(form.commit(&store, &change));
        assert!(notice(&form).0.contains(newer), "{:?}", form.notice);
        assert_eq!(form.draft.link(), link("PROJ-", newer, true));

        // An edit that renames a pattern someone else changed in the meantime stores the new
        // one and keeps the changed one: nothing the form never showed is deleted.
        form.clear_draft();
        store.upsert_autolink(&link("PROJ-", JIRA, false)).unwrap();
        form.reload(&store);
        assert!(form.begin_edit("PROJ-"));
        form.draft.set_value(PatternField::Prefix, "PLAT-");
        let rename = form.submit().unwrap();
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
        assert!(form.begin_edit("PROJ-"));
        form.draft.set_value(PatternField::Prefix, "GONE-");
        let rename = form.submit().unwrap();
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
        form.reload(&store);

        // A pattern removed elsewhere: toggling says so and writes nothing; removing is a no-op.
        form.clear_draft();
        store.upsert_autolink(&link("OPS-", JIRA, false)).unwrap();
        form.reload(&store);
        store.remove_autolink("OPS-").unwrap();
        let change = form.set_reference("OPS-", true).unwrap();
        assert!(!form.commit(&store, &change));
        assert_eq!(
            notice(&form),
            (
                "Nothing was changed: no pattern with the prefix OPS- is stored any more",
                true
            )
        );
        assert!(
            form.rows().is_empty(),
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
        let mut form = PatternForm::load(&store).unwrap();

        // Adding `proj-` says which pattern it replaces, then replaces it: still two rows.
        let lower = "https://jira.example.com/browse/proj-<num>";
        typed(&mut form, "proj-", lower);
        assert_eq!(
            form.draft_note().as_deref(),
            Some(
                "This replaces the stored pattern PROJ- → https://jira.example.com/browse/PROJ-<num>."
            )
        );
        let change = form.submit().unwrap();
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
        assert!(form.begin_edit("proj-"));
        form.draft.set_value(PatternField::Prefix, "Proj-");
        assert_eq!(form.draft_note(), None);
        let change = form.submit().unwrap();
        assert!(form.commit(&store, &change));
        assert!(notice(&form).0.starts_with("Updated pattern Proj- → "));
        assert_eq!(store.list_autolinks().unwrap().len(), 2);

        // Renaming onto another stored prefix replaces that one and leaves one row.
        assert!(form.begin_edit("Proj-"));
        form.draft.set_value(PatternField::Prefix, "ops-");
        assert!(form.draft_note().unwrap().contains("OPS- → "));
        let change = form.submit().unwrap();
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
        let mut form = PatternForm::load(&store).unwrap();
        let before = store.list_autolinks().unwrap();

        // An ignored pattern cannot be toggled; it has to be edited into a valid one.
        let refused = form.set_reference("BAD-", false).unwrap_err();
        assert!(
            refused.starts_with("Pattern BAD- is ignored (") && refused.contains("Edit it"),
            "{refused}"
        );
        assert!(form.set_reference("NOPE-", true).is_err());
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
        assert!(form.begin_edit("BAD-"));
        form.draft
            .set_value(PatternField::Template, "https://x.example.com/<num>");
        let change = form.submit().unwrap();
        assert!(form.commit(&store, &change));
        assert_eq!(form.row("BAD-").unwrap().problem, None);
        assert!(form.changed);
    }

    #[test]
    fn rows_follow_the_store_and_an_edit_of_a_removed_pattern_becomes_an_add() {
        let store = store_with(&[link("PROJ-", JIRA, false)]);
        let mut form = PatternForm::load(&store).unwrap();
        assert!(form.begin_edit("PROJ-"));

        // `glintdiff autolink remove` in a terminal while the form is open.
        store.remove_autolink("PROJ-").unwrap();
        form.reload(&store);
        assert!(form.rows().is_empty());
        assert_eq!(form.draft.editing, None);
        assert_eq!(form.draft.prefix, "PROJ-", "what was typed is kept");
        assert_eq!(form.submit_label(), "Add Pattern");

        form.clear_draft();
        assert!(form.draft.is_blank());
    }

    #[test]
    fn the_scope_names_the_repository_and_where_an_import_reads_from() {
        let scope = |remote: Option<&str>, host: Option<&str>| {
            PatternScope::new(remote, "app".into(), host)
        };
        let on_github = scope(Some("git@github.com:acme/app.git"), None);
        assert_eq!(
            on_github.note(),
            "Only for acme/app: other repositories have patterns of their own."
        );
        assert_eq!(
            on_github.import_label().as_deref(),
            Some("Import from acme/app on GitHub")
        );
        // No remote, or one elsewhere: the folder's name, and nothing to import from.
        let elsewhere = "https://git.example.com/acme/tools/app.git";
        for remote in [None, Some(elsewhere)] {
            let scope = scope(remote, None);
            assert_eq!(
                scope.note(),
                "Only for app: other repositories have patterns of their own."
            );
            assert_eq!(scope.import_label(), None);
        }
        // The reviewer said that this host is a GitHub.
        let own = scope(
            Some("https://git.example.com/acme/app.git"),
            Some("git.example.com"),
        );
        assert_eq!(own.github.as_deref(), Some("acme/app"));
    }

    #[test]
    fn an_import_is_marked_running_once_and_reports_what_it_did() {
        let store = store_with(&[link("OLD-", "https://old.example.com/<num>", true)]);
        let mut form = PatternForm::load(&store).unwrap();
        let repo = GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            repo: "app".into(),
        };

        assert!(form.begin_import());
        assert!(form.importing);
        assert!(!form.begin_import(), "a second import does not start");

        // What was read is merged: other prefixes stay.
        let fetched = || {
            Ok((
                repo.clone(),
                vec![
                    link("PROJ-", JIRA, false),
                    link("old-", "https://new.example.com/<num>", true),
                ],
            ))
        };
        let report = |message: &str, changed| {
            Ok(ImportReport {
                message: message.to_string(),
                changed,
            })
        };
        let outcome = store_imported(&store, fetched());
        assert_eq!(
            outcome,
            report(
                "Imported 2 patterns from acme/app on GitHub: 1 added, 1 updated, 0 unchanged.",
                true
            )
        );
        assert!(form.finish_import(outcome));
        form.reload(&store);
        assert!(!form.importing && !notice(&form).1 && form.changed);
        assert_eq!(form.notice.as_ref().unwrap().kind, NoticeKind::Changed);
        assert_eq!(form.rows().len(), 2);

        // An import that finds everything stored already, or nothing at all, changed nothing:
        // the form does not claim a change that Cancel would then be said to leave in place.
        let mut form = PatternForm::load(&store).unwrap();
        assert!(form.begin_import());
        let outcome = store_imported(&store, fetched());
        assert_eq!(
            outcome,
            report(
                "Imported 2 patterns from acme/app on GitHub: 0 added, 0 updated, 2 unchanged.",
                false
            )
        );
        assert!(!form.finish_import(outcome));
        assert!(!form.changed && !form.importing && !notice(&form).1);
        // Which is said without calling it a success.
        assert_eq!(form.notice.as_ref().unwrap().kind, NoticeKind::Unchanged);
        assert_eq!(
            store_imported(&store, Ok((repo.clone(), Vec::new()))),
            report(
                "acme/app has no autolink references on GitHub, so nothing was imported.",
                false
            )
        );
        assert_eq!(
            store_imported(&store, Ok((repo.clone(), vec![link("ONE-", JIRA, true)]))),
            report(
                "Imported 1 pattern from acme/app on GitHub: 1 added, 0 updated, 0 unchanged.",
                true
            )
        );

        // A failure is said in the provider's own words, without the error kind in front.
        assert!(form.begin_import());
        let failed = store_imported(
            &store,
            Err(CoreError::Provider(
                "GitHub authentication required: run `gh auth login` or set GITHUB_TOKEN".into(),
            )),
        );
        assert_eq!(
            failed.as_ref().unwrap_err(),
            "Nothing was imported: GitHub authentication required: run `gh auth login` or set \
             GITHUB_TOKEN"
        );
        assert!(!form.finish_import(failed));
        form.reload(&store);
        assert!(!form.importing && notice(&form).1 && !form.changed);
        assert_eq!(form.rows().len(), 3, "the stored patterns are untouched");

        // What an error advises for the command line is left out of a form that can add
        // patterns itself.
        let refused = store_imported(
            &store,
            Err(CoreError::AutolinkImport {
                reason: "reading autolinks needs admin access to acme/app on GitHub".into(),
                cli_hint: "ask an admin to run `gh api repos/acme/app/autolinks`".into(),
            }),
        );
        assert_eq!(
            refused.unwrap_err(),
            "Nothing was imported: reading autolinks needs admin access to acme/app on GitHub. \
             Patterns can be added here by hand."
        );
    }

    #[test]
    fn a_fetch_runs_in_the_background_and_refuses_a_remote_that_is_not_on_github() {
        fn wait(fetch: &PatternFetch) -> Result<(GitHubRepoRef, Vec<Autolink>)> {
            loop {
                if let Some(outcome) = fetch.poll() {
                    return outcome;
                }
                thread::sleep(std::time::Duration::from_millis(2));
            }
        }

        // The real fetch refuses another host before any request is made.
        let fetch = PatternFetch::start(
            "https://gitlab.example.com/acme/app.git",
            &AppConfig::default(),
            crate::providers::fetch_github_autolinks,
        );
        let store = store_with(&[]);
        let refused = store_imported(&store, wait(&fetch)).unwrap_err();
        assert!(
            refused.starts_with("Nothing was imported: the Git remote")
                && refused.contains("is not on GitHub")
                && refused.ends_with("Patterns can be added here by hand.")
                && !refused.contains("glintdiff autolink"),
            "{refused}"
        );
        assert!(store.list_autolinks().unwrap().is_empty());

        // A fetch that answers is handed over once.
        fn answers(remote: &str, _: &AppConfig) -> Result<(GitHubRepoRef, Vec<Autolink>)> {
            assert_eq!(remote, "git@github.com:acme/app.git");
            Ok((
                GitHubRepoRef {
                    host: "github.com".into(),
                    owner: "acme".into(),
                    repo: "app".into(),
                },
                vec![link("PROJ-", JIRA, false)],
            ))
        }
        let fetch = PatternFetch::start(
            "git@github.com:acme/app.git",
            &AppConfig::default(),
            answers,
        );
        let (repo, links) = wait(&fetch).unwrap();
        assert_eq!((repo.owner.as_str(), links.len()), ("acme", 1));
    }
}
