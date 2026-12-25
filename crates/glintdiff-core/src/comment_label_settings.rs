//! Frontend-neutral Settings form for comment labels (`[comments] labels`), shared by
//! `glintdiff-tui` and `glintdiff-gui`.
//!
//! The rows are the five system labels, read-only and always first, then every entry of
//! `[comments] labels` in the draft, in its order. Each action takes the draft's entries and
//! changes them in place: a frontend hands it `&mut draft.comments.labels`, so a change is part
//! of the Settings draft like any other setting ([`crate::settings_changes::SettingId::CommentLabels`]):
//! Save writes it, Cancel drops it, and Reset / Revert put the whole list back.
//!
//! What a label may be is decided by [`crate::comment_labels`]: the form reads the entries with
//! [`read_config_entries`] and checks a name with the same rules. An entry that reading leaves
//! out (no name, a name that is not a label, a system name, a repeated name, a `blocking` that
//! is not true or false) is shown as a row with its warning and can be moved or removed, never
//! edited: an action on another row leaves it as written. A change to a label sets only the
//! keys it is about, so a key the form does not know stays in the entry.

use crate::comment_labels::{
    LabelIcon, RESERVED_COLOUR_KEY, SystemLabel, display_name, label_name_problem,
    read_config_entries,
};

/// Name of the section in a sidebar or heading.
pub const SECTION_LABEL: &str = "Comment Labels";
/// Name of the section where room is short, such as a tab bar.
pub const SECTION_SHORT_LABEL: &str = "Labels";
/// Words a settings search finds the section and its rows by.
pub const SEARCH_TERMS: &str = "comment comments labels label tags tag prefix blocking blocker \
     non-blocking change question nit praise icon custom built-in order";
/// What a label is and where they appear, as two sentences.
pub const ABOUT: [&str; 2] = [
    "A comment starts with its label and a colon, such as nit: …; the comment composer picks one with Tab.",
    "The built-in labels come first and cannot be changed. Labels added here follow them, in this order; their colour comes from the theme.",
];
/// Heading of the system labels.
pub const SYSTEM_HEADING: &str = "Built-in labels";
/// Heading of the configured labels.
pub const CUSTOM_HEADING: &str = "Custom labels";
/// Shown in place of the configured labels when there are none.
pub const EMPTY: &str = "No custom labels yet.";
/// Label of the action that starts a new label.
pub const ADD_LABEL: &str = "Add label";
/// What a system label row says it is.
pub const BUILT_IN: &str = "built-in";

/// The icons the draft can have, in the order a picker shows and steps through them: none
/// (the neutral icon), then the custom icons.
pub const ICON_CHOICES: [LabelIcon; 7] = [
    LabelIcon::Neutral,
    LabelIcon::Star,
    LabelIcon::Lightbulb,
    LabelIcon::Note,
    LabelIcon::Check,
    LabelIcon::Bookmark,
    LabelIcon::Flag,
];

/// The names of [`ICON_CHOICES`], for a segmented control.
pub const ICON_CHOICE_LABELS: [&str; 7] = [
    "None",
    "Star",
    "Lightbulb",
    "Note",
    "Check",
    "Bookmark",
    "Flag",
];

/// The name an icon is shown with: its name in `config.toml`, `none` for the neutral icon.
pub fn icon_label(icon: LabelIcon) -> &'static str {
    icon.name().unwrap_or("none")
}

/// What a row says about blocking.
pub fn blocking_label(blocking: bool) -> &'static str {
    if blocking { "blocks" } else { "does not block" }
}

/// Which row: one of the system labels, or the entry of `[comments] labels` at this index.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LabelRowId {
    System(SystemLabel),
    Entry(usize),
}

/// What kind of label a row shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LabelRowKind {
    /// One of the five system labels: no action applies.
    System,
    /// A configured label that is in use.
    Custom,
    /// An entry of `[comments] labels` that is left out when read. It can be moved or removed.
    Skipped,
}

/// One row of the section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelRow {
    pub id: LabelRowId,
    pub kind: LabelRowKind,
    /// The label, or for a skipped entry whatever name it has (`entry 3` when it has none).
    pub name: String,
    pub icon: LabelIcon,
    pub blocking: bool,
    /// What reading the entry left out or changed, without where it is in the file.
    pub warnings: Vec<String>,
}

impl LabelRow {
    /// The name with its first letter in upper case, as the composer shows it.
    pub fn display_name(&self) -> String {
        match self.kind {
            LabelRowKind::Skipped => self.name.clone(),
            _ => display_name(&self.name),
        }
    }

    pub fn is_system(&self) -> bool {
        self.kind == LabelRowKind::System
    }

    /// Whether its name, icon and blocking can be changed.
    pub fn can_edit(&self) -> bool {
        self.kind == LabelRowKind::Custom
    }

    /// Whether it can be removed or moved.
    pub fn can_remove(&self) -> bool {
        self.kind != LabelRowKind::System
    }

    /// The row's value in one line: `built-in · blocks`, `star · does not block`, or that it
    /// is skipped.
    pub fn summary(&self) -> String {
        match self.kind {
            LabelRowKind::System => format!("{BUILT_IN} · {}", blocking_label(self.blocking)),
            LabelRowKind::Custom => format!(
                "{} · {}",
                icon_label(self.icon),
                blocking_label(self.blocking)
            ),
            LabelRowKind::Skipped => "skipped".to_string(),
        }
    }
}

/// The rows of `entries`, the draft's `[comments] labels`: the system labels, then every entry.
pub fn rows(entries: &[toml::Value]) -> Vec<LabelRow> {
    let system = SystemLabel::ALL.into_iter().map(|label| LabelRow {
        id: LabelRowId::System(label),
        kind: LabelRowKind::System,
        name: label.as_str().to_string(),
        icon: label.icon(),
        blocking: label.blocks(),
        warnings: Vec::new(),
    });
    let configured = read_config_entries(entries)
        .into_iter()
        .zip(entries)
        .enumerate()
        .map(|(index, (read, entry))| {
            let warnings = read.warnings.iter().map(|w| without_location(w)).collect();
            match read.label {
                Some(label) => LabelRow {
                    id: LabelRowId::Entry(index),
                    kind: LabelRowKind::Custom,
                    name: label.name,
                    icon: label.icon,
                    blocking: label.blocking,
                    warnings,
                },
                None => LabelRow {
                    id: LabelRowId::Entry(index),
                    kind: LabelRowKind::Skipped,
                    name: entry
                        .get("name")
                        .and_then(toml::Value::as_str)
                        .map_or_else(|| format!("entry {}", index + 1), str::to_string),
                    icon: LabelIcon::Neutral,
                    blocking: false,
                    warnings,
                },
            }
        });
    system.chain(configured).collect()
}

/// A warning of [`read_config_entries`] without the `comments.labels[i] "name": ` it starts
/// with: the row already says which entry it is about.
fn without_location(warning: &str) -> String {
    let rest = warning
        .strip_prefix("comments.labels[")
        .and_then(|rest| rest.split_once("]"))
        .map_or(warning, |(_, rest)| rest);
    let rest = match rest.strip_prefix(" \"") {
        Some(named) => named.split_once("\"").map_or(rest, |(_, after)| after),
        None => rest,
    };
    let rest = rest.strip_prefix(':').unwrap_or(rest).trim_start();
    let mut chars = rest.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => warning.to_string(),
    }
}

/// The label being added or edited.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LabelDraft {
    pub name: String,
    pub icon: LabelIcon,
    pub blocking: bool,
    /// Name of the configured label being edited; `None` while adding a new one.
    pub editing: Option<String>,
}

impl LabelDraft {
    /// Whether nothing has been typed.
    pub fn is_blank(&self) -> bool {
        self.name.trim().is_empty()
    }

    /// Index of the draft's icon in [`ICON_CHOICES`].
    pub fn icon_index(&self) -> usize {
        ICON_CHOICES
            .iter()
            .position(|icon| *icon == self.icon)
            .unwrap_or(0)
    }

    /// Steps the icon through [`ICON_CHOICES`], around at either end.
    pub fn step_icon(&mut self, delta: isize) {
        self.icon = step_icon(self.icon, delta);
    }
}

/// The icon `delta` steps from `icon` in [`ICON_CHOICES`], around at either end.
pub fn step_icon(icon: LabelIcon, delta: isize) -> LabelIcon {
    let len = ICON_CHOICES.len() as isize;
    let at = ICON_CHOICES.iter().position(|i| *i == icon).unwrap_or(0) as isize;
    ICON_CHOICES[(at + delta).rem_euclid(len) as usize]
}

/// What the last action did, or why it was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelNotice {
    pub text: String,
    pub is_error: bool,
}

/// The section's state outside the draft config: the label being added or edited and what the
/// last action did. The labels themselves are the draft's `[comments] labels`, which every
/// action takes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LabelForm {
    pub draft: LabelDraft,
    /// The draft as it was put into the form, before the reviewer changed it.
    opened: LabelDraft,
    pub notice: Option<LabelNotice>,
}

impl LabelForm {
    /// Starts a new, empty label.
    pub fn begin_add(&mut self) {
        self.open_draft(LabelDraft::default());
    }

    /// Loads a configured label into the draft for editing. A system label and a skipped
    /// entry are refused, with the reason as the notice.
    pub fn begin_edit(&mut self, entries: &[toml::Value], id: LabelRowId) -> bool {
        let row = match self.editable_row(entries, id, "edited") {
            Ok(row) => row,
            Err(reason) => return self.fail(reason),
        };
        self.open_draft(LabelDraft {
            name: row.name.clone(),
            icon: row.icon,
            blocking: row.blocking,
            editing: Some(row.name),
        });
        self.notice = None;
        true
    }

    /// Drops what was typed. The labels do not change.
    pub fn clear_draft(&mut self) {
        self.open_draft(LabelDraft::default());
    }

    fn open_draft(&mut self, draft: LabelDraft) {
        self.opened = draft.clone();
        self.draft = draft;
    }

    /// Whether the draft holds something that would be lost with the form: a label that is
    /// being added, or one opened for editing that was changed or is not stored any more.
    pub fn draft_is_unsaved(&self) -> bool {
        let shown = |draft: &LabelDraft| {
            let draft = draft.clone();
            (
                draft.name,
                draft.icon,
                draft.blocking,
                draft.editing.is_some(),
            )
        };
        !self.draft.is_blank() && shown(&self.draft) != shown(&self.opened)
    }

    /// Heading of the draft: adding, or which label is edited.
    pub fn draft_title(&self) -> String {
        match &self.draft.editing {
            Some(name) => format!("Edit label {name}"),
            None => "Add a label".to_string(),
        }
    }

    /// Label of the action that applies the draft.
    pub fn submit_label(&self) -> &'static str {
        if self.draft.editing.is_some() {
            "Update Label"
        } else {
            "Add Label"
        }
    }

    /// Why the draft's name cannot be used; `None` when it can, and while nothing is typed.
    pub fn draft_problem(&self, entries: &[toml::Value]) -> Option<String> {
        if self.draft.is_blank() {
            return None;
        }
        name_problem(
            entries,
            self.draft.name.trim(),
            self.draft.editing.as_deref(),
        )
    }

    /// Writes the draft into `entries`: a new entry at the end, or the edited label's entry
    /// changed in place. Refused, with the reason as the notice, when the name cannot be used.
    /// Returns whether `entries` changed.
    pub fn submit(&mut self, entries: &mut Vec<toml::Value>) -> bool {
        let name = self.draft.name.trim().to_string();
        if name.is_empty() {
            return self.fail("Enter a name for the label first.".to_string());
        }
        if let Some(problem) = name_problem(entries, &name, self.draft.editing.as_deref()) {
            return self.fail(problem);
        }
        let edited = self
            .draft
            .editing
            .as_deref()
            .and_then(|editing| custom_index(entries, editing));
        // The label was edited away under the draft (a removal, Revert or Reset): the draft
        // does not come back as a new label.
        if let (Some(editing), None) = (self.draft.editing.clone(), edited) {
            self.clear_draft();
            return self.fail(format!("Label {editing} is no longer in the list."));
        }
        let message = match edited {
            Some(index) => {
                let mut table = entries[index].as_table().cloned().unwrap_or_default();
                write_label(&mut table, &name, self.draft.icon, self.draft.blocking);
                entries[index] = toml::Value::Table(table);
                match self.draft.editing.as_deref() {
                    Some(old) if old != name => format!("Renamed label {old} to {name}."),
                    _ => format!("Updated label {name}."),
                }
            }
            None => {
                let mut table = toml::map::Map::new();
                write_label(&mut table, &name, self.draft.icon, self.draft.blocking);
                entries.push(toml::Value::Table(table));
                format!("Added label {name}.")
            }
        };
        self.clear_draft();
        self.done(message)
    }

    /// Sets the icon of a configured label. Returns whether `entries` changed.
    pub fn set_icon(
        &mut self,
        entries: &mut [toml::Value],
        id: LabelRowId,
        icon: LabelIcon,
    ) -> bool {
        let row = match self.editable_row(entries, id, "edited") {
            Ok(row) => row,
            Err(reason) => return self.fail(reason),
        };
        let LabelRowId::Entry(index) = id else {
            return false;
        };
        if row.icon == icon && entries[index].get("icon").is_some() == icon.name().is_some() {
            return false;
        }
        if let Some(table) = entries[index].as_table_mut() {
            write_icon(table, icon);
        }
        // An open edit of the same label shows, and later writes, what the row now says.
        if self.draft.editing.as_deref() == Some(row.name.as_str()) {
            self.draft.icon = icon;
            self.opened.icon = icon;
        }
        self.done(format!(
            "Label {} now has the icon {}.",
            row.name,
            icon_label(icon)
        ))
    }

    /// Sets whether a configured label blocks by default. Returns whether `entries` changed.
    pub fn set_blocking(
        &mut self,
        entries: &mut [toml::Value],
        id: LabelRowId,
        blocking: bool,
    ) -> bool {
        let row = match self.editable_row(entries, id, "edited") {
            Ok(row) => row,
            Err(reason) => return self.fail(reason),
        };
        let LabelRowId::Entry(index) = id else {
            return false;
        };
        if row.blocking == blocking {
            return false;
        }
        if let Some(table) = entries[index].as_table_mut() {
            write_blocking(table, blocking);
        }
        if self.draft.editing.as_deref() == Some(row.name.as_str()) {
            self.draft.blocking = blocking;
            self.opened.blocking = blocking;
        }
        self.done(format!("Label {} {}.", row.name, blocking_label(blocking)))
    }

    /// Removes an entry, a configured label or a skipped one. A system label is refused.
    /// Returns whether `entries` changed.
    pub fn remove(&mut self, entries: &mut Vec<toml::Value>, id: LabelRowId) -> bool {
        let index = match self.movable_index(entries, id, "removed") {
            Ok(index) => index,
            Err(reason) => return self.fail(reason),
        };
        let name = row_name(entries, index);
        entries.remove(index);
        if self
            .draft
            .editing
            .as_deref()
            .is_some_and(|editing| custom_index(entries, editing).is_none())
        {
            self.draft.editing = None;
        }
        self.done(format!("Removed label {name}."))
    }

    /// Moves an entry `delta` places up (negative) or down among the entries. A system label
    /// keeps its place. Returns whether `entries` changed; false at either end.
    pub fn move_by(&mut self, entries: &mut [toml::Value], id: LabelRowId, delta: isize) -> bool {
        let index = match self.movable_index(entries, id, "moved") {
            Ok(index) => index,
            Err(reason) => return self.fail(reason),
        };
        let Some(target) = index
            .checked_add_signed(delta)
            .filter(|target| *target < entries.len())
        else {
            return false;
        };
        entries.swap(index, target);
        let name = row_name(entries, target);
        self.done(format!(
            "Moved label {name} {}.",
            if delta < 0 { "up" } else { "down" }
        ))
    }

    /// Shows why an action was refused. Returns false, for an action that changed nothing.
    pub fn fail(&mut self, text: String) -> bool {
        self.notice = Some(LabelNotice {
            text,
            is_error: true,
        });
        false
    }

    fn done(&mut self, text: String) -> bool {
        self.notice = Some(LabelNotice {
            text,
            is_error: false,
        });
        true
    }

    /// The configured label at `id`, or why it cannot be `what` (`edited`).
    fn editable_row(
        &self,
        entries: &[toml::Value],
        id: LabelRowId,
        what: &str,
    ) -> Result<LabelRow, String> {
        let row = rows(entries)
            .into_iter()
            .find(|row| row.id == id)
            .ok_or_else(|| "That label is not there any more.".to_string())?;
        match row.kind {
            LabelRowKind::System => Err(system_refusal(&row.name, what)),
            LabelRowKind::Skipped => Err(format!(
                "{} is skipped and cannot be {what} here: remove it, or correct it in config.toml.",
                row.name
            )),
            LabelRowKind::Custom => Ok(row),
        }
    }

    /// The index of the entry at `id`, or why it cannot be `what` (`removed`, `moved`).
    fn movable_index(
        &self,
        entries: &[toml::Value],
        id: LabelRowId,
        what: &str,
    ) -> Result<usize, String> {
        match id {
            LabelRowId::System(label) => Err(system_refusal(label.as_str(), what)),
            LabelRowId::Entry(index) if index < entries.len() => Ok(index),
            LabelRowId::Entry(_) => Err("That label is not there any more.".to_string()),
        }
    }
}

/// Why a system label cannot be `what`.
fn system_refusal(name: &str, what: &str) -> String {
    let rest = if what == "moved" {
        "keeps its place before the custom labels".to_string()
    } else {
        format!("cannot be {what}")
    };
    format!("{} is a built-in label and {rest}.", display_name(name))
}

/// Why `name` cannot be the name of a configured label, other than the one called `editing`.
fn name_problem(entries: &[toml::Value], name: &str, editing: Option<&str>) -> Option<String> {
    if let Some(problem) = label_name_problem(name) {
        return Some(sentence(&problem));
    }
    if SystemLabel::from_name(name).is_some() {
        return Some(format!("{name} is a built-in label: pick another name."));
    }
    if name == RESERVED_COLOUR_KEY {
        return Some(format!(
            "{name} is reserved for the colour of other labels: pick another name."
        ));
    }
    let taken = rows(entries)
        .iter()
        .any(|row| row.kind == LabelRowKind::Custom && row.name == name)
        && editing != Some(name);
    taken.then(|| format!("There is a label called {name} already."))
}

/// The index of the entry that gives the configured label `name`.
fn custom_index(entries: &[toml::Value], name: &str) -> Option<usize> {
    rows(entries).into_iter().find_map(|row| match row.id {
        LabelRowId::Entry(index) if row.kind == LabelRowKind::Custom && row.name == name => {
            Some(index)
        }
        _ => None,
    })
}

/// The name of the entry at `index`, as its row shows it.
fn row_name(entries: &[toml::Value], index: usize) -> String {
    rows(entries)
        .into_iter()
        .find(|row| row.id == LabelRowId::Entry(index))
        .map_or_else(String::new, |row| row.name)
}

/// Sets the keys of a label in an entry, keeping any other key it has. The neutral icon and
/// `blocking = false` are written as no key, as [`crate::comment_labels::LabelSet::to_config`]
/// does.
fn write_label(
    table: &mut toml::map::Map<String, toml::Value>,
    name: &str,
    icon: LabelIcon,
    blocking: bool,
) {
    table.insert("name".to_string(), toml::Value::String(name.to_string()));
    write_icon(table, icon);
    write_blocking(table, blocking);
}

/// Sets the `icon` key of an entry; the neutral icon is no key.
fn write_icon(table: &mut toml::map::Map<String, toml::Value>, icon: LabelIcon) {
    match icon.name() {
        Some(icon) => {
            table.insert("icon".to_string(), toml::Value::String(icon.to_string()));
        }
        None => {
            table.remove("icon");
        }
    }
}

/// Sets the `blocking` key of an entry; `false` is no key.
fn write_blocking(table: &mut toml::map::Map<String, toml::Value>, blocking: bool) {
    if blocking {
        table.insert("blocking".to_string(), toml::Value::Boolean(true));
    } else {
        table.remove("blocking");
    }
}

/// A message as a sentence: first letter in upper case, a full stop at the end.
fn sentence(message: &str) -> String {
    let mut chars = message.chars();
    let mut out: String = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    };
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comment_labels::LabelSet;
    use crate::config::AppConfig;

    fn entries(toml_text: &str) -> Vec<toml::Value> {
        let cfg: AppConfig = toml::from_str(toml_text).unwrap();
        cfg.comments.labels
    }

    fn two_labels() -> Vec<toml::Value> {
        entries(
            r#"
            [comments]
            labels = [
              { name = "praise", icon = "star" },
              { name = "security", icon = "flag", blocking = true },
            ]
            "#,
        )
    }

    fn names(entries: &[toml::Value]) -> Vec<String> {
        rows(entries).into_iter().map(|row| row.name).collect()
    }

    #[test]
    fn rows_list_the_system_labels_first_read_only_then_the_custom_labels_in_order() {
        let list = rows(&two_labels());
        assert_eq!(
            names(&two_labels()),
            [
                "blocker", "change", "question", "nit", "comment", "praise", "security"
            ]
        );
        for row in &list[..5] {
            assert!(row.is_system());
            assert!(!row.can_edit() && !row.can_remove(), "{}", row.name);
            assert!(row.summary().starts_with("built-in · "));
        }
        assert!(list[0].blocking && !list[1].blocking);
        assert_eq!(list[0].icon, LabelIcon::Stop);
        assert_eq!(list[5].id, LabelRowId::Entry(0));
        assert_eq!(list[5].summary(), "star · does not block");
        assert_eq!(list[6].summary(), "flag · blocks");
        assert_eq!(list[6].display_name(), "Security");
        assert!(list[5].can_edit() && list[5].can_remove());
    }

    #[test]
    fn system_labels_cannot_be_removed_edited_or_moved() {
        let mut form = LabelForm::default();
        let mut labels = two_labels();
        let before = labels.clone();
        let nit = LabelRowId::System(SystemLabel::Nit);

        assert!(!form.remove(&mut labels, nit));
        let notice = form.notice.clone().unwrap();
        assert!(notice.is_error);
        assert_eq!(
            notice.text,
            "Nit is a built-in label and cannot be removed."
        );

        assert!(!form.begin_edit(&labels, nit));
        assert_eq!(
            form.notice.as_ref().unwrap().text,
            "Nit is a built-in label and cannot be edited."
        );
        assert!(form.draft.editing.is_none());

        assert!(!form.set_icon(&mut labels, nit, LabelIcon::Star));
        assert!(!form.set_blocking(&mut labels, nit, true));
        assert!(!form.move_by(&mut labels, nit, 1));
        assert_eq!(
            form.notice.as_ref().unwrap().text,
            "Nit is a built-in label and keeps its place before the custom labels."
        );
        assert_eq!(labels, before);
    }

    #[test]
    fn a_new_label_is_added_at_the_end_and_its_name_is_checked_with_the_core_rules() {
        let mut form = LabelForm::default();
        let mut labels = two_labels();

        for (name, problem) in [
            (
                "Praise!",
                "A label is a lowercase word: a letter a-z, then letters, digits or '-'.",
            ),
            ("nit", "nit is a built-in label: pick another name."),
            (
                "custom",
                "custom is reserved for the colour of other labels: pick another name.",
            ),
            ("praise", "There is a label called praise already."),
            (
                "a-very-long-label-name-indeed",
                "A label is at most 24 characters.",
            ),
        ] {
            form.draft.name = name.to_string();
            assert_eq!(
                form.draft_problem(&labels).as_deref(),
                Some(problem),
                "{name}"
            );
            assert!(!form.submit(&mut labels));
            assert_eq!(form.notice.as_ref().unwrap().text, problem);
        }
        form.draft.name = String::new();
        assert_eq!(form.draft_problem(&labels), None);
        assert!(!form.submit(&mut labels));

        form.draft = LabelDraft {
            name: " idea ".to_string(),
            icon: LabelIcon::Lightbulb,
            blocking: false,
            editing: None,
        };
        assert!(form.submit(&mut labels));
        assert_eq!(form.notice.as_ref().unwrap().text, "Added label idea.");
        assert!(form.draft.is_blank());
        let row = rows(&labels).pop().unwrap();
        assert_eq!(
            (row.name.as_str(), row.icon),
            ("idea", LabelIcon::Lightbulb)
        );
        assert_eq!(labels.len(), 3);
    }

    #[test]
    fn a_label_opened_for_editing_is_unsaved_only_once_it_is_changed() {
        let mut form = LabelForm::default();
        let mut labels = two_labels();
        assert!(!form.draft_is_unsaved());
        let id = LabelRowId::Entry(1);
        assert!(form.begin_edit(&labels, id));
        assert!(!form.draft_is_unsaved());
        // Its row's own icon and blocking buttons change the entry, not the draft.
        assert!(form.set_icon(&mut labels, id, LabelIcon::Bookmark));
        assert!(form.set_blocking(&mut labels, id, false));
        assert!(!form.draft_is_unsaved());

        form.draft.name = "safety".to_string();
        assert!(form.draft_is_unsaved());
        form.draft.name = "security".to_string();
        assert!(!form.draft_is_unsaved());
        form.draft.blocking = true;
        assert!(form.draft_is_unsaved());

        // With its entry gone the form holds the only copy.
        assert!(form.begin_edit(&labels, id));
        assert!(form.remove(&mut labels, id));
        assert!(form.draft_is_unsaved());
        form.clear_draft();
        assert!(!form.draft_is_unsaved());
        form.begin_add();
        form.draft.name = "praise".to_string();
        assert!(form.draft_is_unsaved());
    }

    #[test]
    fn an_edit_changes_the_entry_in_place_and_keeps_its_name_free_for_itself() {
        let mut form = LabelForm::default();
        let mut labels = two_labels();
        assert!(form.begin_edit(&labels, LabelRowId::Entry(1)));
        assert_eq!(form.draft_title(), "Edit label security");
        assert_eq!(form.submit_label(), "Update Label");
        assert_eq!(form.draft.icon, LabelIcon::Flag);
        assert!(form.draft.blocking);
        // Its own name is not a duplicate.
        assert_eq!(form.draft_problem(&labels), None);

        form.draft.name = "praise".to_string();
        assert!(!form.submit(&mut labels));

        form.draft.name = "safety".to_string();
        form.draft.blocking = false;
        form.draft.step_icon(-1);
        assert_eq!(form.draft.icon, LabelIcon::Bookmark);
        assert!(form.submit(&mut labels));
        assert_eq!(
            form.notice.as_ref().unwrap().text,
            "Renamed label security to safety."
        );
        let row = &rows(&labels)[6];
        assert_eq!(
            (row.name.as_str(), row.icon, row.blocking),
            ("safety", LabelIcon::Bookmark, false)
        );
        assert!(labels[1].get("blocking").is_none());
        assert_eq!(labels.len(), 2);
    }

    #[test]
    fn icon_and_blocking_are_set_on_one_label_and_the_icon_steps_around() {
        let mut form = LabelForm::default();
        let mut labels = two_labels();
        assert!(form.set_icon(&mut labels, LabelRowId::Entry(0), LabelIcon::Neutral));
        assert!(labels[0].get("icon").is_none());
        assert!(!form.set_icon(&mut labels, LabelRowId::Entry(0), LabelIcon::Neutral));
        assert!(form.set_blocking(&mut labels, LabelRowId::Entry(0), true));
        assert_eq!(rows(&labels)[5].summary(), "none · blocks");
        assert!(!form.set_blocking(&mut labels, LabelRowId::Entry(0), true));

        assert_eq!(step_icon(LabelIcon::Flag, 1), LabelIcon::Neutral);
        assert_eq!(step_icon(LabelIcon::Neutral, -1), LabelIcon::Flag);
        assert_eq!(step_icon(LabelIcon::Neutral, 1), LabelIcon::Star);
        assert_eq!(ICON_CHOICE_LABELS.len(), ICON_CHOICES.len());
    }

    #[test]
    fn a_row_changed_during_its_edit_is_kept_by_the_update() {
        let mut form = LabelForm::default();
        let mut labels = two_labels();
        assert!(form.begin_edit(&labels, LabelRowId::Entry(1)));
        assert!(form.set_blocking(&mut labels, LabelRowId::Entry(1), false));
        assert!(form.set_icon(&mut labels, LabelRowId::Entry(1), LabelIcon::Star));
        assert!(!form.draft.blocking);
        assert_eq!(form.draft.icon, LabelIcon::Star);
        // Another label's change leaves the draft alone.
        assert!(form.set_blocking(&mut labels, LabelRowId::Entry(0), true));
        assert!(!form.draft.blocking);

        form.draft.name = "safety".to_string();
        assert!(form.submit(&mut labels));
        let row = &rows(&labels)[6];
        assert_eq!(
            (row.name.as_str(), row.icon, row.blocking),
            ("safety", LabelIcon::Star, false)
        );
    }

    #[test]
    fn an_edit_of_a_label_that_is_gone_is_refused_and_not_added() {
        let mut form = LabelForm::default();
        let mut labels = two_labels();
        assert!(form.begin_edit(&labels, LabelRowId::Entry(1)));
        // Revert or Reset swaps the list under the draft.
        labels.truncate(1);
        assert!(!form.submit(&mut labels));
        assert_eq!(
            form.notice.as_ref().unwrap().text,
            "Label security is no longer in the list."
        );
        assert_eq!(&names(&labels)[5..], ["praise"]);
        assert_eq!(form.draft.editing, None);
        assert!(form.draft.is_blank());
    }

    #[test]
    fn entries_move_among_themselves_and_stop_at_either_end() {
        let mut form = LabelForm::default();
        let mut labels = two_labels();
        assert!(!form.move_by(&mut labels, LabelRowId::Entry(0), -1));
        assert!(!form.move_by(&mut labels, LabelRowId::Entry(1), 1));
        assert!(form.move_by(&mut labels, LabelRowId::Entry(1), -1));
        assert_eq!(
            form.notice.as_ref().unwrap().text,
            "Moved label security up."
        );
        assert_eq!(&names(&labels)[5..], ["security", "praise"]);
        assert!(form.move_by(&mut labels, LabelRowId::Entry(0), 1));
        assert_eq!(&names(&labels)[5..], ["praise", "security"]);
    }

    #[test]
    fn a_removal_takes_the_entry_out_and_ends_an_edit_of_it() {
        let mut form = LabelForm::default();
        let mut labels = two_labels();
        assert!(form.begin_edit(&labels, LabelRowId::Entry(0)));
        assert!(form.remove(&mut labels, LabelRowId::Entry(0)));
        assert_eq!(form.notice.as_ref().unwrap().text, "Removed label praise.");
        assert_eq!(&names(&labels)[5..], ["security"]);
        // The edit carries on as a new label.
        assert_eq!(form.draft.editing, None);
        assert_eq!(form.draft.name, "praise");
        assert!(!form.remove(&mut labels, LabelRowId::Entry(3)));
    }

    #[test]
    fn skipped_entries_are_rows_with_their_warning_and_are_kept_by_other_changes() {
        let mut labels = entries(
            r#"
            [comments]
            labels = [
              { name = "praise", icon = "pencil", tone = "warm" },
              { name = "blocker" },
              { name = "praise" },
              42,
              { name = "odd", blocking = "yes" },
            ]
            "#,
        );
        let list = rows(&labels);
        let shown: Vec<(&str, LabelRowKind, Vec<String>)> = list[5..]
            .iter()
            .map(|row| (row.name.as_str(), row.kind, row.warnings.clone()))
            .collect();
        assert_eq!(
            shown,
            [
                (
                    "praise",
                    LabelRowKind::Custom,
                    vec![
                        "Unknown key \"tone\" ignored (a label has name, icon and blocking; its colour comes from the theme)".to_string(),
                        "Icon \"pencil\" belongs to a built-in label, using the default icon".to_string(),
                    ]
                ),
                (
                    "blocker",
                    LabelRowKind::Skipped,
                    vec!["\"blocker\" is a built-in label and cannot be redefined, skipped".to_string()]
                ),
                (
                    "praise",
                    LabelRowKind::Skipped,
                    vec!["The label is listed twice, skipped".to_string()]
                ),
                (
                    "entry 4",
                    LabelRowKind::Skipped,
                    vec!["Not a label table, skipped".to_string()]
                ),
                (
                    "odd",
                    LabelRowKind::Skipped,
                    vec!["Blocking must be true or false, skipped".to_string()]
                ),
            ]
        );

        let mut form = LabelForm::default();
        assert!(!form.begin_edit(&labels, LabelRowId::Entry(3)));
        assert!(form.notice.as_ref().unwrap().text.contains("is skipped"));
        assert!(!form.set_blocking(&mut labels, LabelRowId::Entry(4), true));

        // A change to the first label sets its keys only; the skipped entries stay as written.
        let before = labels.clone();
        assert!(form.set_blocking(&mut labels, LabelRowId::Entry(0), true));
        assert_eq!(labels[0].get("tone"), before[0].get("tone"));
        assert_eq!(labels[0].get("icon"), before[0].get("icon"));
        assert_eq!(labels[1..], before[1..]);
        form.draft.name = "idea".to_string();
        assert!(form.submit(&mut labels));
        assert_eq!(labels[1..5], before[1..]);

        // A skipped entry can be moved and removed.
        assert!(form.move_by(&mut labels, LabelRowId::Entry(3), -1));
        assert!(form.remove(&mut labels, LabelRowId::Entry(2)));
        assert_eq!(form.notice.as_ref().unwrap().text, "Removed label entry 3.");
        assert_eq!(labels.len(), 5);
    }

    #[test]
    fn what_the_form_writes_reads_back_as_the_labels_shown_through_a_save() {
        let mut form = LabelForm::default();
        let mut cfg = AppConfig::default();
        form.draft = LabelDraft {
            name: "praise".to_string(),
            icon: LabelIcon::Star,
            ..LabelDraft::default()
        };
        assert!(form.submit(&mut cfg.comments.labels));
        form.draft = LabelDraft {
            name: "security".to_string(),
            icon: LabelIcon::Flag,
            blocking: true,
            editing: None,
        };
        assert!(form.submit(&mut cfg.comments.labels));
        assert!(form.move_by(&mut cfg.comments.labels, LabelRowId::Entry(1), -1));

        let saved = toml::to_string_pretty(&cfg).unwrap();
        let back: AppConfig = toml::from_str(&saved).unwrap();
        assert_eq!(back.comments, cfg.comments);
        let (set, warnings) = back.comments.label_set();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            set,
            LabelSet::with_custom([
                crate::comment_labels::CustomLabel {
                    name: "security".to_string(),
                    icon: LabelIcon::Flag,
                    blocking: true,
                },
                crate::comment_labels::CustomLabel {
                    name: "praise".to_string(),
                    icon: LabelIcon::Star,
                    blocking: false,
                },
            ])
        );

        // Removing every label removes `[comments]` from the file.
        assert!(form.remove(&mut cfg.comments.labels, LabelRowId::Entry(0)));
        assert!(form.remove(&mut cfg.comments.labels, LabelRowId::Entry(0)));
        assert!(!toml::to_string_pretty(&cfg).unwrap().contains("comments"));
    }
}
