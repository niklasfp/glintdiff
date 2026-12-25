//! The two views of the workspace and the side panel tabs each one shows.
//!
//! `WorkspaceView::Review` is the review of a diff target; `WorkspaceView::Repo` browses the
//! repository itself. The code and configuration keep the name `inspector` for the side panel,
//! while every user-facing label is read from [`InspectorTab::label`], so a rename happens in
//! one place.
//!
//! Later phases build on the types here: File Info content, the blame gutter, branches and
//! repository search. A view-aware decision belongs in this module, not in a frontend.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::diff::{DiffLineKind, FileDiff};
use crate::git::FileChangeStat;
use crate::store::{CommentState, DiffSide, ReviewComment};

/// Which view of a review the workspace shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceView {
    /// The changed files of the active diff target, with comments and the pull request.
    #[default]
    Review,
    /// The repository itself, read-only and without a diff target's changed-file focus.
    Repo,
}

impl WorkspaceView {
    /// The other view.
    pub fn toggled(self) -> Self {
        match self {
            Self::Review => Self::Repo,
            Self::Repo => Self::Review,
        }
    }

    /// The word the switcher shows for the view.
    pub fn label(self) -> &'static str {
        match self {
            Self::Review => "Review",
            Self::Repo => "Repo",
        }
    }
}

/// The main pane's mode: the diff of the focused file, or its read-only source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MainViewMode {
    #[default]
    Diff,
    Source,
}

/// The tab of the side panel that has the keyboard and the body.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum InspectorTab {
    #[default]
    Comments,
    AstSymbols,
    PrAndIssues,
    FileInfo,
    Assistant,
}

/// The word the tab strip shows for the pull request and issues tab. A rename is this one
/// line; the title reads it too.
const PR_AND_ISSUES_LABEL: &str = "PR & Jira";

/// Review View's tabs, in the order `1`–`4` and `]` walk them.
const REVIEW_TABS: [InspectorTab; 4] = [
    InspectorTab::Comments,
    InspectorTab::AstSymbols,
    InspectorTab::PrAndIssues,
    InspectorTab::Assistant,
];

/// Repo View's tabs, in the order `1`–`3` and `]` walk them.
const REPO_TABS: [InspectorTab; 3] = [
    InspectorTab::AstSymbols,
    InspectorTab::FileInfo,
    InspectorTab::Assistant,
];

impl InspectorTab {
    /// The tabs `view` shows, in order.
    pub fn tabs_for(view: WorkspaceView) -> &'static [InspectorTab] {
        match view {
            WorkspaceView::Review => &REVIEW_TABS,
            WorkspaceView::Repo => &REPO_TABS,
        }
    }

    /// The tab a view opens on when it has no remembered tab of its own.
    pub fn default_for(view: WorkspaceView) -> Self {
        match view {
            WorkspaceView::Review => Self::Comments,
            WorkspaceView::Repo => Self::AstSymbols,
        }
    }

    /// Whether this tab belongs to `view`.
    pub fn in_view(self, view: WorkspaceView) -> bool {
        Self::tabs_for(view).contains(&self)
    }

    /// The tab strip's word for the tab, in one place for both frontends.
    pub fn label(self) -> &'static str {
        match self {
            Self::Comments => "Comments",
            Self::AstSymbols => "AST",
            Self::PrAndIssues => PR_AND_ISSUES_LABEL,
            Self::FileInfo => "File Info",
            Self::Assistant => "AI",
        }
    }

    /// The tab's name where there is room for it: the side panel's title and the help text.
    pub fn title(self) -> &'static str {
        match self {
            Self::Comments => "Comments",
            Self::AstSymbols => "AST Symbols",
            Self::PrAndIssues => PR_AND_ISSUES_LABEL,
            Self::FileInfo => "File Info",
            Self::Assistant => "Assistant",
        }
    }

    /// The tab `]` goes to in `view`: the next one shown, wrapping to the first.
    pub fn next(self, view: WorkspaceView) -> Self {
        let tabs = Self::tabs_for(view);
        match tabs.iter().position(|tab| *tab == self) {
            Some(index) => tabs[(index + 1) % tabs.len()],
            None => tabs[0],
        }
    }

    /// The tab `[` or `gT` goes to in `view`: the previous one shown, wrapping to the last.
    pub fn previous(self, view: WorkspaceView) -> Self {
        let tabs = Self::tabs_for(view);
        match tabs.iter().position(|tab| *tab == self) {
            Some(0) | None => tabs[tabs.len() - 1],
            Some(index) => tabs[index - 1],
        }
    }

    /// The tab a digit key picks in `view`: `1` is the first tab shown there. A digit past the
    /// last tab picks nothing, so `4` does nothing in Repo View.
    pub fn numbered(view: WorkspaceView, digit: char) -> Option<Self> {
        let index = match digit {
            '1' => 0,
            '2' => 1,
            '3' => 2,
            '4' => 3,
            _ => return None,
        };
        Self::tabs_for(view).get(index).copied()
    }

    /// The tab a view shows when `self` is not one of its own: the view's default.
    pub fn or_default_for(self, view: WorkspaceView) -> Self {
        if self.in_view(view) {
            self
        } else {
            Self::default_for(view)
        }
    }
}

/// What one view remembers for the next time it is shown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewMemory {
    /// The tab the side panel showed, if it belongs to the view.
    pub inspector_tab: Option<InspectorTab>,
    /// The file or folder the navigator's cursor rested on, by path.
    pub nav_cursor: Option<String>,
    /// The navigator's first visible row.
    pub nav_scroll: usize,
    /// The folders the reviewer collapsed in this view.
    pub collapsed_dirs: BTreeSet<String>,
    /// The file the main pane showed last.
    pub last_path: Option<String>,
    /// The new-side line the main pane's cursor was on.
    pub last_line: u32,
    /// The main pane's mode in this view.
    pub main_view_mode: MainViewMode,
    /// The branch, tag or commit Repo View browses, when it is not the working tree. Its tree,
    /// Source view, symbols, previews and blame are read at that revision, and everything that
    /// would write into the working tree is refused.
    pub browse_ref: Option<crate::refs::BrowseRef>,
}

/// Per-view state kept while the workspace runs: which view is active and what each one
/// remembers. A frontend copies its live fields in before a switch and reads them back after.
#[derive(Clone, Debug)]
pub struct WorkspaceViews {
    active: WorkspaceView,
    review: ViewMemory,
    repo: ViewMemory,
}

impl Default for WorkspaceViews {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceViews {
    pub fn new() -> Self {
        Self {
            active: WorkspaceView::Review,
            review: ViewMemory::default(),
            repo: ViewMemory::default(),
        }
    }

    /// The workspace opening straight in `view`.
    pub fn opening_in(view: WorkspaceView) -> Self {
        Self {
            active: view,
            ..Self::new()
        }
    }

    pub fn active(&self) -> WorkspaceView {
        self.active
    }

    /// Makes `view` the active one. The memory of the view left behind stays as it is.
    pub fn set_active(&mut self, view: WorkspaceView) {
        self.active = view;
    }

    /// The memory of the active view.
    pub fn memory(&self) -> &ViewMemory {
        self.memory_of(self.active)
    }

    /// The memory of the active view, to copy live fields into.
    pub fn memory_mut(&mut self) -> &mut ViewMemory {
        let active = self.active;
        self.memory_of_mut(active)
    }

    pub fn memory_of(&self, view: WorkspaceView) -> &ViewMemory {
        match view {
            WorkspaceView::Review => &self.review,
            WorkspaceView::Repo => &self.repo,
        }
    }

    pub fn memory_of_mut(&mut self, view: WorkspaceView) -> &mut ViewMemory {
        match view {
            WorkspaceView::Review => &mut self.review,
            WorkspaceView::Repo => &mut self.repo,
        }
    }
}

/// A change the gutter shows beside one line of a source file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SourceGutterChange {
    #[default]
    Unchanged,
    Added,
    /// A line that changed together with a removed one.
    Modified,
}

/// The gutter mark of one new-side line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SourceGutterLine {
    pub change: SourceGutterChange,
    /// A removed line stood above this one.
    pub deleted_before: bool,
    /// A removed line stood below this one.
    pub deleted_after: bool,
    /// How many open or addressed comments of the review are anchored here.
    pub comments: usize,
}

impl SourceGutterLine {
    /// Whether the line has any mark at all.
    pub fn is_marked(&self) -> bool {
        self.change != SourceGutterChange::Unchanged
            || self.deleted_before
            || self.deleted_after
            || self.comments > 0
    }

    /// The one-character bar the gutter draws, or a space.
    pub fn bar(&self) -> &'static str {
        match (self.change, self.deleted_before || self.deleted_after) {
            (SourceGutterChange::Added, _) => "+",
            (SourceGutterChange::Modified, _) => "~",
            (SourceGutterChange::Unchanged, true) => "-",
            (SourceGutterChange::Unchanged, false) => " ",
        }
    }
}

/// Where a source file's lines changed and where its new-side comments are, for Repo View's
/// read-only source pane.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceDiffGutter {
    pub path: String,
    /// One mark per line of the new side of the file, in order.
    pub lines: Vec<SourceGutterLine>,
}

impl SourceDiffGutter {
    /// Builds the gutter of `path` from the file's diff and the review's comments. Comments
    /// on the old side are left to Review View: a source file shows the new side only.
    pub fn compute(path: &str, diff: &FileDiff, comments: &[ReviewComment]) -> Self {
        let mut lines = vec![SourceGutterLine::default(); diff.total_new_lines];
        if !lines.is_empty() {
            let mut last_new: Option<u32> = None;
            for hunk in &diff.hunks {
                let hunk_lines = &hunk.lines;
                let mut index = 0;
                while index < hunk_lines.len() {
                    match hunk_lines[index].kind {
                        DiffLineKind::Context => {
                            last_new = hunk_lines[index].new_line.or(last_new);
                            index += 1;
                        }
                        DiffLineKind::Added => {
                            let Some(new_line) = hunk_lines[index].new_line else {
                                index += 1;
                                continue;
                            };
                            if let Some(mark) = lines.get_mut((new_line - 1) as usize) {
                                mark.change = SourceGutterChange::Added;
                            }
                            last_new = Some(new_line);
                            index += 1;
                        }
                        DiffLineKind::Deleted => {
                            // A block of removed lines is followed by the block of lines that
                            // replaced it. The pairs are modifications; only deletions left
                            // without a partner are a deletion of the file's text.
                            let mut removed = 0usize;
                            while index < hunk_lines.len()
                                && hunk_lines[index].kind == DiffLineKind::Deleted
                            {
                                removed += 1;
                                index += 1;
                            }
                            let first_added = index;
                            let mut added = 0usize;
                            while index < hunk_lines.len()
                                && hunk_lines[index].kind == DiffLineKind::Added
                            {
                                added += 1;
                                index += 1;
                            }
                            let paired = removed.min(added);
                            for offset in 0..added {
                                let line_index = first_added + offset;
                                let Some(new_line) = hunk_lines[line_index].new_line else {
                                    continue;
                                };
                                if let Some(mark) = lines.get_mut((new_line - 1) as usize) {
                                    mark.change = if offset < paired {
                                        SourceGutterChange::Modified
                                    } else {
                                        SourceGutterChange::Added
                                    };
                                }
                                last_new = Some(new_line);
                            }
                            if removed > added {
                                match last_new {
                                    Some(new_line) => {
                                        if let Some(mark) = lines.get_mut((new_line - 1) as usize) {
                                            mark.deleted_after = true;
                                        }
                                    }
                                    None => {
                                        let first = lines.first_mut();
                                        if let Some(first) = first {
                                            first.deleted_before = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        for comment in comments {
            if comment.side != DiffSide::New
                || !matches!(comment.state, CommentState::Open | CommentState::Addressed)
            {
                continue;
            }
            let Some(start) = comment.start_line.filter(|line| *line > 0) else {
                continue;
            };
            if lines.is_empty() || start as usize > lines.len() {
                continue;
            }
            let end = comment
                .end_line
                .unwrap_or(start)
                .max(start)
                .min(lines.len() as u32);
            for line in start..=end {
                if let Some(mark) = lines.get_mut((line - 1) as usize) {
                    mark.comments += 1;
                }
            }
        }

        Self {
            path: path.to_string(),
            lines,
        }
    }

    /// The mark of 1-based new-side `line`.
    pub fn at(&self, line: u32) -> Option<&SourceGutterLine> {
        line.checked_sub(1)
            .and_then(|index| self.lines.get(index as usize))
    }

    /// How many comments the gutter marks in total.
    pub fn comment_count(&self) -> usize {
        self.lines.iter().map(|line| line.comments).sum()
    }

    /// Whether nothing is marked.
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|line| !line.is_marked())
    }
}

/// What Repo View's tree knows about one repository file besides its path: its language and
/// whether it is generated or vendored. Worked out once per listing on the worker thread, never
/// while a frame is drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoFileInfo {
    pub path: String,
    /// The language the file is read as, when it has an AST language.
    pub language: Option<&'static str>,
    pub generated: bool,
    pub vendored: bool,
}

impl RepoFileInfo {
    /// Classifies a repository listing. Only paths are read: no file is opened, so this stays
    /// cheap even for [`crate::git::MAX_REPO_FILES`] paths.
    pub fn classify(
        paths: impl IntoIterator<Item = String>,
        attrs: &crate::classify::GitAttributes,
    ) -> Vec<Self> {
        paths
            .into_iter()
            .map(|path| Self {
                language: crate::ast::AstLanguage::from_path(&path).map(|lang| lang.name()),
                generated: crate::classify::is_generated_path(&path, attrs),
                vendored: crate::classify::is_vendored_path(&path, attrs),
                path,
            })
            .collect()
    }
}

/// The filters of Repo View's file tree: a path substring, one language, and whether generated
/// and vendored files are hidden. Both frontends apply them through [`Self::matches`], so the
/// tree shows the same files in each.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TreeFilters {
    /// A substring of the path, matched without case.
    pub path: String,
    /// One language's name from [`RepoFileInfo::language`].
    pub language: Option<String>,
    /// Hide files that are generated or vendored.
    pub hide_generated: bool,
}

impl TreeFilters {
    /// Whether any filter is set.
    pub fn is_active(&self) -> bool {
        !self.path.is_empty() || self.language.is_some() || self.hide_generated
    }

    /// The typed part of a path as [`Self::is_in_path`] compares it.
    pub fn needle(&self) -> String {
        self.path.to_lowercase()
    }

    /// Whether the name or a folder of `path` has `needle` in it, without regard to case. An
    /// empty one is in every path.
    pub fn is_in_path(path: &str, needle: &str) -> bool {
        needle.is_empty() || path.to_lowercase().contains(needle)
    }

    /// Whether the tree shows `info`.
    pub fn matches(&self, info: &RepoFileInfo) -> bool {
        self.matches_with(info, &self.needle())
    }

    /// The files of `files` the tree shows. The path filter is lowered once for the listing,
    /// not once per file.
    pub fn matching<'a>(
        &'a self,
        files: &'a [RepoFileInfo],
    ) -> impl Iterator<Item = &'a RepoFileInfo> + 'a {
        let needle = self.needle();
        files
            .iter()
            .filter(move |info| self.matches_with(info, &needle))
    }

    fn matches_with(&self, info: &RepoFileInfo, path_filter: &str) -> bool {
        !(self.hide_generated && (info.generated || info.vendored))
            && !self
                .language
                .as_deref()
                .is_some_and(|language| info.language != Some(language))
            && Self::is_in_path(&info.path, path_filter)
    }

    /// The languages the tree holds, sorted, for the language picker.
    pub fn languages(files: &[RepoFileInfo]) -> Vec<String> {
        let mut languages: Vec<String> = files
            .iter()
            .filter_map(|info| info.language.map(str::to_string))
            .collect();
        languages.sort();
        languages.dedup();
        languages
    }

    /// `12 of 480 files` while a filter is set; `None` when the whole tree shows.
    pub fn summary(&self, shown: usize, total: usize) -> Option<String> {
        (self.is_active() && shown != total).then(|| format!("{shown} of {total} files"))
    }
}

/// The status badge a repository tree row shows for a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeBadge {
    Modified,
    Added,
    Deleted,
    Untracked,
    Renamed,
    Copied,
    TypeChanged,
    Submodule,
}

impl TreeBadge {
    pub fn label(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Untracked => "?",
            Self::Renamed => "R",
            Self::Copied => "C",
            Self::TypeChanged => "T",
            Self::Submodule => "S",
        }
    }

    /// The badge of a change row, or `None` for a path the diff target does not change.
    pub fn of(stat: &FileChangeStat) -> Self {
        if stat.is_untracked {
            return Self::Untracked;
        }
        Self::of_review(stat)
    }

    /// The badge Review View has always shown for a change row: an untracked file is `A`, as
    /// its kind says. `?` belongs to Repo View's tree.
    pub fn of_review(stat: &FileChangeStat) -> Self {
        match stat.kind {
            crate::git::FileChangeKind::Added => Self::Added,
            crate::git::FileChangeKind::Modified => Self::Modified,
            crate::git::FileChangeKind::Deleted => Self::Deleted,
            crate::git::FileChangeKind::Renamed { .. } => Self::Renamed,
            crate::git::FileChangeKind::Copied { .. } => Self::Copied,
            crate::git::FileChangeKind::TypeChanged => Self::TypeChanged,
            crate::git::FileChangeKind::Submodule => Self::Submodule,
        }
    }
}

/// A repository tree for Repo View: every path the tree shows and the badge of each one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoTree {
    pub paths: Vec<String>,
    pub badges: std::collections::BTreeMap<String, TreeBadge>,
}

impl RepoTree {
    /// The tree of the repository's files merged with the changed rows: a deleted path is
    /// still in the tree, with `D`, and a rename's old path is there too, so both ends of
    /// every change have a row.
    pub fn build(files: &[String], entries: &[crate::ReviewedFileEntry]) -> Self {
        let mut paths: BTreeSet<&str> = files.iter().map(String::as_str).collect();
        let mut badges = std::collections::BTreeMap::new();
        for entry in entries {
            let stat = &entry.stat;
            badges.insert(stat.path.clone(), TreeBadge::of(stat));
            if stat.kind == crate::git::FileChangeKind::Deleted {
                paths.insert(stat.path.as_str());
            }
            if let Some(old) = &stat.old_path {
                paths.insert(old.as_str());
                badges.entry(old.clone()).or_insert(TreeBadge::Deleted);
            }
        }
        Self {
            paths: paths.into_iter().map(str::to_string).collect(),
            badges,
        }
    }

    /// The badge of `path`.
    pub fn badge(&self, path: &str) -> Option<TreeBadge> {
        self.badges.get(path).copied()
    }
}

/// What both frontends say when the repository listing stopped at its cap. `None` when the
/// whole repository is listed.
pub fn repo_files_notice(truncated: bool, cap: usize) -> Option<String> {
    truncated.then(|| {
        format!(
            "This repository has more than {cap} files: the tree shows the first {cap} in path order."
        )
    })
}

/// The sentence of Repo View's dirty summary chip, which leads back to Review View.
pub fn repo_chip_label(changed: usize, additions: usize, deletions: usize) -> String {
    format!("{changed} changed · +{additions} -{deletions} → Review")
}

/// What both apps say when a comment is attempted in Repo View.
pub const REPO_VIEW_COMMENT_REFUSAL: &str =
    "Comments belong to Review View: press \\ or gv to review the change.";

/// What both apps say when context is expanded in Repo View, which has no diff.
pub const CONTEXT_IN_REPO_VIEW_MESSAGE: &str =
    "Context lines belong to Review View: press \\ to review the change.";

/// What both apps say when a switch to Review View finds no changed file to open.
pub const NO_CHANGED_FILE_MESSAGE: &str = "No changed file to open in Review View.";

/// One row of the File Info tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfoRow {
    pub label: &'static str,
    pub value: String,
    /// The commit this row opens, when it is a recent commit of a file dossier.
    pub commit: Option<String>,
    /// A heading above the rows that follow it: the label is empty and the value is the
    /// heading.
    pub heading: bool,
    /// The row opens the file's history in the commits list.
    pub file_history: bool,
    /// The row turns the blame gutter on for the file in the pane, as `B` does.
    pub blame: bool,
}

impl FileInfoRow {
    /// A metadata row.
    pub fn new(label: &'static str, value: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
            commit: None,
            heading: false,
            file_history: false,
            blame: false,
        }
    }

    /// A heading above the rows that follow.
    pub fn heading(value: impl Into<String>) -> Self {
        Self {
            label: "",
            value: value.into(),
            commit: None,
            heading: true,
            file_history: false,
            blame: false,
        }
    }

    /// The action that opens the file's history in the commits list.
    pub fn file_history(value: impl Into<String>) -> Self {
        Self {
            label: "File history",
            value: value.into(),
            commit: None,
            heading: false,
            file_history: true,
            blame: false,
        }
    }

    /// A recent commit of a file dossier, which `Enter` or a click opens.
    pub fn commit(label: &'static str, value: impl Into<String>, oid: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
            commit: Some(oid.into()),
            heading: false,
            file_history: false,
            blame: false,
        }
    }

    /// The row that turns the blame gutter on for the file in the pane, as `B` does.
    pub fn blame(label: &'static str, value: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
            commit: None,
            heading: false,
            file_history: false,
            blame: true,
        }
    }
}

/// `1 addition`, `2 additions`.
pub fn count_noun(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

/// The File Info tab's rows for the source file in the pane, built once when that file loads.
pub fn file_info_rows(
    source: &crate::SourceFileView,
    entry: Option<&crate::git::FileChangeStat>,
) -> Vec<FileInfoRow> {
    let mut rows = vec![
        FileInfoRow::new("Path", source.path.clone()),
        FileInfoRow::new(
            "Content",
            if source.blob.is_binary {
                "binary"
            } else {
                "text"
            },
        ),
        FileInfoRow::new("Size", format!("{} bytes", source.blob.size)),
    ];
    // Of a file whose text was not read, nothing in it was counted.
    let was_read = !source.blob.is_binary && !source.blob.truncated;
    if was_read {
        let lines = source.blob.text.lines().count();
        rows.push(FileInfoRow::new("Lines", lines.to_string()));
    }
    let change = match entry {
        Some(entry) => {
            let badge = TreeBadge::of(entry).label();
            match crate::preview::in_place_of_counts(entry) {
                Some(said) => format!("{badge} · {said}"),
                None if !entry.has_counts() => badge.to_string(),
                None => format!(
                    "{badge} · {}, {}",
                    count_noun(entry.additions, "addition"),
                    count_noun(entry.deletions, "deletion")
                ),
            }
        }
        None => "not part of this review".to_string(),
    };
    rows.push(FileInfoRow::new("Change", change));
    if was_read {
        let symbols = source.symbols.len();
        rows.push(FileInfoRow::new(
            "Symbols",
            format!("{symbols} in this file"),
        ));
    }
    rows
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::diff::{DiffOptions, compute_file_diff};
    use crate::git::{FileChangeKind, FileChangeStat};
    use crate::store::{AnchorKind, CardFold};

    /// What `file_info_rows` says under `label` for a file read as `blob`.
    fn fact(
        blob: crate::git::SourceFileBlob,
        stat: &FileChangeStat,
        label: &str,
    ) -> Option<String> {
        let source = crate::SourceFileView {
            path: blob.path.clone(),
            blob: std::sync::Arc::new(blob),
            symbols: Vec::new(),
            comments: Vec::new(),
            preview: None,
            change: None,
        };
        let rows = file_info_rows(&source, Some(stat));
        let row = rows.into_iter().find(|row| row.label == label);
        row.map(|row| row.value)
    }

    #[test]
    fn the_facts_of_a_file_whose_lines_were_not_counted_count_none() {
        let blob = |is_binary, truncated| crate::git::SourceFileBlob {
            path: "src/big.rs".into(),
            bytes: None,
            text: String::new(),
            is_binary,
            truncated,
            size: 3 << 20,
            from_disk: true,
        };
        let stat = |is_binary, truncated| FileChangeStat {
            path: "src/big.rs".into(),
            is_binary,
            truncated,
            old_size: 5,
            new_size: 3 << 20,
            net_diff_hash: "hash".into(),
            ..Default::default()
        };
        for (is_binary, truncated, change) in
            [(false, true, "M · 3.0 MiB"), (true, false, "M · Binary")]
        {
            let said = |label| {
                fact(
                    blob(is_binary, truncated),
                    &stat(is_binary, truncated),
                    label,
                )
            };
            assert_eq!(said("Change").as_deref(), Some(change));
            assert_eq!(said("Lines"), None);
            assert_eq!(said("Symbols"), None);
            assert!(said("Size").is_some());
        }
        // A file that was read keeps its numbers, also where they are none.
        let said = |label| fact(blob(false, false), &stat(false, false), label);
        assert_eq!(
            said("Change").as_deref(),
            Some("M · 0 additions, 0 deletions")
        );
        assert_eq!(said("Lines").as_deref(), Some("0"));
        assert_eq!(said("Symbols").as_deref(), Some("0 in this file"));
        // Counts that are on their way are not none.
        let waiting = FileChangeStat {
            stats_pending: true,
            net_diff_hash: String::new(),
            ..stat(false, false)
        };
        assert_eq!(
            fact(blob(false, false), &waiting, "Change").as_deref(),
            Some("M")
        );
    }

    fn comment(path: &str, side: DiffSide, line: u32, state: CommentState) -> ReviewComment {
        ReviewComment {
            id: 1,
            session_id: 1,
            path: Some(path.to_string()),
            anchor_kind: AnchorKind::Line,
            side,
            start_line: Some(line),
            end_line: None,
            hunk_hash: None,
            label: "comment".into(),
            blocking: false,
            state,
            body: "body".into(),
            snippet: None,
            github_comment_id: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            edited_at: None,
            fold: CardFold::default(),
            replies: Vec::new(),
        }
    }

    #[test]
    fn review_view_walks_its_four_tabs_and_repo_view_its_three() {
        assert_eq!(
            InspectorTab::default_for(WorkspaceView::Review),
            InspectorTab::Comments
        );
        assert_eq!(
            InspectorTab::default_for(WorkspaceView::Repo),
            InspectorTab::AstSymbols
        );
        assert_eq!(
            InspectorTab::tabs_for(WorkspaceView::Review),
            [
                InspectorTab::Comments,
                InspectorTab::AstSymbols,
                InspectorTab::PrAndIssues,
                InspectorTab::Assistant,
            ]
        );
        assert_eq!(
            InspectorTab::tabs_for(WorkspaceView::Repo),
            [
                InspectorTab::AstSymbols,
                InspectorTab::FileInfo,
                InspectorTab::Assistant,
            ]
        );
        assert_eq!(
            InspectorTab::Assistant.next(WorkspaceView::Repo),
            InspectorTab::AstSymbols
        );
        assert_eq!(
            InspectorTab::AstSymbols.previous(WorkspaceView::Repo),
            InspectorTab::Assistant
        );
        assert_eq!(
            InspectorTab::numbered(WorkspaceView::Repo, '3'),
            Some(InspectorTab::Assistant)
        );
        assert_eq!(InspectorTab::numbered(WorkspaceView::Repo, '4'), None);
        assert_eq!(
            InspectorTab::Comments.or_default_for(WorkspaceView::Repo),
            InspectorTab::AstSymbols
        );
    }

    #[test]
    fn every_tab_has_one_label() {
        assert_eq!(InspectorTab::Comments.label(), "Comments");
        assert_eq!(InspectorTab::AstSymbols.label(), "AST");
        assert_eq!(InspectorTab::PrAndIssues.label(), "PR & Jira");
        assert_eq!(InspectorTab::FileInfo.label(), "File Info");
        assert_eq!(InspectorTab::Assistant.label(), "AI");
        assert_eq!(InspectorTab::Comments.title(), "Comments");
        assert_eq!(InspectorTab::AstSymbols.title(), "AST Symbols");
        assert_eq!(InspectorTab::PrAndIssues.title(), "PR & Jira");
        assert_eq!(InspectorTab::Assistant.title(), "Assistant");
    }

    #[test]
    fn the_gutter_marks_added_modified_and_deleted_lines_and_new_side_comments() {
        let diff = compute_file_diff(
            "src/lib.rs",
            None,
            "one\ntwo\nthree\n",
            "one\nTWO\nthree\nfour\n",
            &DiffOptions::default(),
        );
        let comments = [
            comment("src/lib.rs", DiffSide::New, 2, CommentState::Open),
            comment("src/lib.rs", DiffSide::New, 2, CommentState::Addressed),
            comment("src/lib.rs", DiffSide::New, 4, CommentState::Resolved),
            comment("src/lib.rs", DiffSide::Old, 1, CommentState::Open),
        ];
        let gutter = SourceDiffGutter::compute("src/lib.rs", &diff, &comments);
        assert_eq!(gutter.at(1).unwrap().change, SourceGutterChange::Unchanged);
        assert_eq!(gutter.at(1).unwrap().bar(), " ");
        assert_eq!(gutter.at(2).unwrap().change, SourceGutterChange::Modified);
        assert_eq!(gutter.at(2).unwrap().comments, 2);
        assert_eq!(gutter.at(4).unwrap().change, SourceGutterChange::Added);
        assert_eq!(gutter.at(4).unwrap().comments, 0);
        assert_eq!(gutter.comment_count(), 2);
    }

    #[test]
    fn a_pure_deletion_marks_the_line_it_was_removed_after() {
        let diff = compute_file_diff(
            "src/lib.rs",
            None,
            "one\ntwo\nthree\n",
            "one\nthree\n",
            &DiffOptions::default(),
        );
        let gutter = SourceDiffGutter::compute("src/lib.rs", &diff, &[]);
        assert!(gutter.at(1).unwrap().deleted_after);
        assert_eq!(gutter.at(1).unwrap().bar(), "-");
    }

    #[test]
    fn the_repo_tree_keeps_deleted_and_renamed_paths_with_badges() {
        let mut deleted = FileChangeStat {
            path: "gone.rs".into(),
            kind: FileChangeKind::Deleted,
            ..FileChangeStat::default()
        };
        deleted.kind = FileChangeKind::Deleted;
        let renamed = FileChangeStat {
            path: "new.rs".into(),
            old_path: Some("old.rs".into()),
            kind: FileChangeKind::Renamed {
                from: "old.rs".into(),
                similarity: 90,
            },
            ..FileChangeStat::default()
        };
        let untracked = FileChangeStat {
            path: "fresh.rs".into(),
            kind: FileChangeKind::Added,
            is_untracked: true,
            ..FileChangeStat::default()
        };
        let entries = [deleted, renamed, untracked].map(|stat| crate::ReviewedFileEntry {
            stat,
            base_bucket: crate::classify::TriageBucket::Source,
            effective_bucket: crate::classify::TriageBucket::Source,
            status: crate::store::DerivedStatus::Unreviewed,
            open_comments: 0,
            addressed_comments: 0,
            has_snapshot: false,
            marked_hunks: 0,
            shown_reviewed: false,
        });
        let tree = RepoTree::build(&["new.rs".into(), "kept.rs".into()], &entries);
        assert_eq!(tree.badge("gone.rs"), Some(TreeBadge::Deleted));
        assert_eq!(tree.badge("old.rs"), Some(TreeBadge::Deleted));
        assert_eq!(tree.badge("new.rs"), Some(TreeBadge::Renamed));
        assert_eq!(tree.badge("fresh.rs"), Some(TreeBadge::Untracked));
        assert!(tree.paths.iter().any(|path| path == "gone.rs"));
        assert!(tree.paths.iter().any(|path| path == "kept.rs"));
    }

    #[test]
    fn a_view_remembers_its_own_tab() {
        let mut views = WorkspaceViews::new();
        views.memory_mut().inspector_tab = Some(InspectorTab::PrAndIssues);
        views.set_active(WorkspaceView::Repo);
        views.memory_mut().inspector_tab = Some(InspectorTab::FileInfo);
        views.set_active(WorkspaceView::Review);
        assert_eq!(
            views.memory().inspector_tab,
            Some(InspectorTab::PrAndIssues)
        );
        assert_eq!(
            views.memory_of(WorkspaceView::Repo).inspector_tab,
            Some(InspectorTab::FileInfo)
        );
    }

    #[test]
    fn repository_files_are_classified_once_for_the_tree_filters() {
        let attrs = crate::classify::GitAttributes::parse(
            "vendor/** linguist-vendored\nassets/** linguist-generated\n",
        );
        let files = RepoFileInfo::classify(
            [
                "src/main.rs",
                "web/app.ts",
                "Cargo.lock",
                "assets/logo.png",
                "vendor/lib.rs",
                "docs/readme.md",
            ]
            .map(str::to_string),
            &attrs,
        );
        let info = |path: &str| files.iter().find(|file| file.path == path).unwrap();
        assert_eq!(info("src/main.rs").language, Some("Rust"));
        assert_eq!(info("web/app.ts").language, Some("TypeScript"));
        assert_eq!(info("docs/readme.md").language, None);
        assert!(info("Cargo.lock").generated);
        assert!(info("assets/logo.png").generated);
        assert!(info("vendor/lib.rs").vendored);
        assert!(!info("src/main.rs").generated);
        assert_eq!(
            TreeFilters::languages(&files),
            ["Rust", "TypeScript"].map(str::to_string)
        );
    }

    #[test]
    fn the_tree_filters_apply_path_language_and_generated_together() {
        let files = [
            RepoFileInfo {
                path: "src/main.rs".into(),
                language: Some("Rust"),
                generated: false,
                vendored: false,
            },
            RepoFileInfo {
                path: "src/parse.rs".into(),
                language: Some("Rust"),
                generated: false,
                vendored: false,
            },
            RepoFileInfo {
                path: "Cargo.lock".into(),
                language: None,
                generated: true,
                vendored: false,
            },
            RepoFileInfo {
                path: "web/app.ts".into(),
                language: Some("TypeScript"),
                generated: false,
                vendored: false,
            },
        ];
        let mut filters = TreeFilters::default();
        assert!(!filters.is_active());
        assert!(files.iter().all(|file| filters.matches(file)));

        filters.path = "PARSE".into();
        assert_eq!(
            files
                .iter()
                .filter(|file| filters.matches(file))
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            ["src/parse.rs"]
        );

        filters.path.clear();
        filters.language = Some("TypeScript".into());
        assert_eq!(
            files
                .iter()
                .filter(|file| filters.matches(file))
                .map(|file| file.path.as_str())
                .collect::<Vec<_>>(),
            ["web/app.ts"]
        );

        filters.language = None;
        filters.hide_generated = true;
        assert_eq!(files.iter().filter(|file| filters.matches(file)).count(), 3);
        assert_eq!(filters.summary(3, 4), Some("3 of 4 files".to_string()));
    }
}
