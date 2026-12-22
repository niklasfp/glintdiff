//! Frontend-neutral form for the Review Queue's views (`[[review_queue.views]]`), shared by
//! `glintdiff-tui` and `glintdiff-gui`.
//!
//! The rows are the effective views: the configured ones in their order, or the built-in views
//! while none are configured. Each action takes the list of configured views and changes it in
//! place. Settings hands it `&mut draft.review_queue.views`, so a change is part of the
//! Settings draft like any other setting ([`crate::settings_changes::SettingId::ReviewQueueViews`]);
//! the queue hands it the views of `config.toml` as they are saved through [`save_views`],
//! which writes the file at once.
//!
//! - **Nothing disappears.** The first change of a list that is the built-in views writes the
//!   built-in views into it first, and the change is made to them. Removing the last view
//!   empties the list, which is the built-in views again.
//! - **Checked as it is typed.** A name must not be empty or taken by another view. A query
//!   is read with [`ViewQuery::parse`] and planned with [`ViewQuery::source`]; what is wrong
//!   with it is the parser's sentence with the byte span of the term it is about
//!   ([`QueryProblem`]), and a draft with a problem is never written into the list.
//! - **A custom search says so.** A query that is not served from the pull requests that
//!   involve the viewer asks the host its own question when its view is first selected
//!   ([`CUSTOM_SEARCH_NOTE`]).
//! - **Save the filter as a view.** [`combined_query`] is the chosen view's query followed by
//!   the filter line's, so the new view's rows are the rows the queue showed
//!   ([`ViewForm::begin_save_filter`]).
//!
//! A view that `config.toml` holds and that does not parse is a row with its problem: it can
//! be edited, moved and removed, and the tabs leave it out until it is corrected.

use crate::config_paths::ConfigPaths;
use crate::review_queue::query::{Source, ViewQuery};
use crate::review_queue::text::clipped_line;
use crate::review_queue::{QueueView, builtin_views};

/// Name of the section in a sidebar or heading.
pub const SECTION_LABEL: &str = "Review Queue";
/// Name of the section where room is short, such as a tab bar.
pub const SECTION_SHORT_LABEL: &str = "Queue";
/// Words a settings search finds the section and its rows by.
pub const SEARCH_TERMS: &str = "review queue views view query queries filter tabs search \
     custom built-in order pull requests";
/// What a view is and what its query decides, as two sentences.
pub const ABOUT: [&str; 2] = [
    "A view is a name and a query, such as review-requested:@me threads:unresolved; the Review Queue shows a tab for each view, in this order.",
    "A query without review-requested:@me, user-review-requested:@me, reviewed-by:@me, re-review:yes or in:queue is a custom search: its view asks the host its own question.",
];
/// Heading of the list of views.
pub const HEADING: &str = "Views";
/// What the list says while it is the built-in views.
pub const BUILTIN_NOTE: &str = "These are the built-in views. The first change keeps them as your own, so none of them disappears.";
/// What a custom-search query says next to it while it is edited.
pub const CUSTOM_SEARCH_NOTE: &str =
    "This view asks the host its own question: it is fetched when you first select it.";
/// What a query served from the involvement listing says next to it while it is edited.
pub const INVOLVEMENT_NOTE: &str =
    "Served from the pull requests that involve you: it asks the host nothing of its own.";
/// What the form says next to a query that only lists snoozed pull requests (`is:snoozed`).
pub const SNOOZED_NOTE: &str =
    "Lists the snoozed pull requests the other views hold: it asks the host nothing.";
/// Label of the action that starts a new view.
pub const ADD_VIEW: &str = "Add view";
/// Label of the action that empties the list, so the built-in views are shown again.
pub const RESTORE_BUILTINS: &str = "Restore built-in views";
/// Label of the queue's action that saves the chosen view and the filter line as a view.
pub const SAVE_AS_VIEW: &str = "Save as view";
/// Label of the queue's action that shows the views in Settings.
pub const EDIT_VIEWS: &str = "Edit views";
/// What Save as view says while the filter line is empty or cannot be read.
pub const SAVE_FILTER_FIRST: &str = "Type a filter that can be read first: Save as view keeps \
     the view with the filter as a view of its own.";
/// What the name field says a name may be.
pub const NAME_HINT: &str = "one line, not used by another view · e.g. Security";
/// What the query field says a query may hold.
pub const QUERY_HINT: &str =
    "e.g. review-requested:@me repo:acme/app label:bug threads:unresolved sort:updated";

/// What a query is, as the form reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryCheck {
    /// Served from the pull requests that involve the viewer.
    Involvement,
    /// A search of its own, fetched when its view is first selected.
    CustomSearch,
    /// Read from the rows the other views hold: the snoozed ones, asking no host.
    Snoozed,
    /// It cannot be used.
    Problem(QueryProblem),
}

impl QueryCheck {
    /// The sentence next to the query: what it does, or what is wrong with it.
    pub fn sentence(&self) -> &str {
        match self {
            Self::Involvement => INVOLVEMENT_NOTE,
            Self::CustomSearch => CUSTOM_SEARCH_NOTE,
            Self::Snoozed => SNOOZED_NOTE,
            Self::Problem(problem) => &problem.message,
        }
    }

    pub fn problem(&self) -> Option<&QueryProblem> {
        match self {
            Self::Problem(problem) => Some(problem),
            _ => None,
        }
    }

    pub fn is_custom_search(&self) -> bool {
        *self == Self::CustomSearch
    }
}

/// Why a query cannot be used: the parser's or the planner's sentence, and the byte span of
/// the text it is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryProblem {
    pub message: String,
    pub start: usize,
    pub end: usize,
}

impl QueryProblem {
    /// `text` cut around the span: before, the marked part, after. The span is moved onto
    /// character boundaries and into the text, so any text cuts without a panic.
    pub fn split<'a>(&self, text: &'a str) -> (&'a str, &'a str, &'a str) {
        let floor = |mut at: usize| {
            at = at.min(text.len());
            while !text.is_char_boundary(at) {
                at -= 1;
            }
            at
        };
        let start = floor(self.start);
        let end = floor(self.end.max(start));
        (&text[..start], &text[start..end], &text[end..])
    }
}

/// Reads `text` as the form does: [`ViewQuery::parse`], then [`ViewQuery::source`].
pub fn check_query(text: &str) -> QueryCheck {
    if text.trim().is_empty() {
        return QueryCheck::Problem(QueryProblem {
            message: "A view needs a query.".to_string(),
            start: 0,
            end: text.len(),
        });
    }
    let problem = |error: crate::review_queue::query::QueryError| {
        QueryCheck::Problem(QueryProblem {
            message: error.message,
            start: error.start,
            end: error.end,
        })
    };
    match ViewQuery::parse(text) {
        Err(error) => problem(error),
        Ok(query) => match query.source() {
            Ok(Source::Involvement) => QueryCheck::Involvement,
            Ok(Source::Search(_)) => QueryCheck::CustomSearch,
            Ok(Source::Held) => QueryCheck::Snoozed,
            Err(error) => problem(error),
        },
    }
}

/// The query of a view made from `view_query` and what the filter line holds: the view's
/// terms and then the filter's, so it answers for a row as the two together do, and a `sort:`
/// of the filter wins over the view's as it does on screen.
pub fn combined_query(view_query: &str, filter: &str) -> String {
    match (view_query.trim(), filter.trim()) {
        (view, "") => view.to_string(),
        ("", filter) => filter.to_string(),
        (view, filter) => format!("{view} {filter}"),
    }
}

/// One view of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewRow {
    /// Its place in the effective views, which is its place in the list once the list holds
    /// the built-in views.
    pub index: usize,
    pub name: String,
    pub query: String,
    /// The list is the built-in views, because none are configured.
    pub builtin: bool,
    pub check: QueryCheck,
    /// Why the name cannot stay as it is: empty, or used by an earlier view.
    pub name_problem: Option<String>,
}

impl ViewRow {
    /// The name as a row shows it, `View 3` when it has none.
    pub fn display_name(&self) -> String {
        let name = clipped_line(&self.name, 60);
        if name.is_empty() {
            format!("View {}", self.index + 1)
        } else {
            name
        }
    }

    /// Whether the tabs show it.
    pub fn is_usable(&self) -> bool {
        self.check.problem().is_none()
    }

    /// The row's kind in a few words: `custom search`, `involvement`, or that it is left out.
    pub fn summary(&self) -> &'static str {
        match self.check {
            QueryCheck::Involvement => "involvement",
            QueryCheck::CustomSearch => "custom search",
            QueryCheck::Snoozed => "snoozed rows",
            QueryCheck::Problem(_) => "not shown: its query cannot be used",
        }
    }

    /// What is wrong with the row, one sentence each: the name, then the query.
    pub fn problems(&self) -> Vec<String> {
        self.name_problem
            .iter()
            .cloned()
            .chain(self.check.problem().map(|p| p.message.clone()))
            .collect()
    }
}

/// Whether `views`, the configured views, is empty, so the built-in views are shown.
pub fn uses_builtins(views: &[QueueView]) -> bool {
    views.is_empty()
}

/// The rows of `views`, the configured views: the built-in views while there are none.
pub fn rows(views: &[QueueView]) -> Vec<ViewRow> {
    let builtin = views.is_empty();
    let effective = if builtin {
        builtin_views()
    } else {
        views.to_vec()
    };
    let mut seen: Vec<String> = Vec::new();
    effective
        .into_iter()
        .enumerate()
        .map(|(index, view)| {
            let name = view.name.trim().to_string();
            let name_problem = if name.is_empty() {
                Some("A view needs a name.".to_string())
            } else if seen.contains(&name) {
                Some(format!(
                    "The view name \"{}\" is used more than once.",
                    clipped_line(&name, 60)
                ))
            } else {
                seen.push(name);
                None
            };
            ViewRow {
                index,
                check: check_query(&view.query),
                name: view.name,
                query: view.query,
                builtin,
                name_problem,
            }
        })
        .collect()
}

// ----- Home's Suggested reviews -----------------------------------------------------------

/// Heading of the rows that set Home's Suggested reviews.
pub const HOME_HEADING: &str = "Suggested reviews on Home";
/// Words a settings search finds those rows by.
pub const HOME_SEARCH_TERMS: &str = "home suggested reviews suggestions start page review \
     queue view filter desktop";
/// Title and description of the switch that shows or hides them.
pub const HOME_SHOW_TITLE: &str = "Show Suggested reviews";
pub const HOME_SHOW_HINT: &str =
    "The first rows of one view on the desktop app's Home; the whole queue is on its page";
/// Title and description of the choice of their view.
pub const HOME_VIEW_TITLE: &str = "From the view";
pub const HOME_VIEW_HINT: &str = "The view their rows come from; the first view unless one is \
     chosen";
/// Title and description of their filter.
pub const HOME_FILTER_TITLE: &str = "Filter";
pub const HOME_FILTER_HINT: &str =
    "Written like a query, applied to the view's rows; empty shows them all";
/// What the filter field says while it is empty.
pub const HOME_FILTER_EMPTY: &str = "No filter: Suggested reviews show the view's first rows.";
/// What the filter field says while what it holds can be read.
pub const HOME_FILTER_READ: &str =
    "Applied to the view's rows in memory: it asks the host nothing of its own.";

/// Reads Home's filter as Home does: only [`ViewQuery::parse`], since a filter needs no
/// source of its own. `None` while it is empty, else the sentence and, when it cannot be
/// read, its problem.
pub fn check_home_filter(text: &str) -> Option<Result<(), QueryProblem>> {
    if text.trim().is_empty() {
        return None;
    }
    Some(
        ViewQuery::parse(text)
            .map(|_| ())
            .map_err(|error| QueryProblem {
                message: format!("Left out, it cannot be read: {}", error.message),
                start: error.start,
                end: error.end,
            }),
    )
}

/// The views Home's Suggested reviews can come from: the names of the views the queue
/// uses for `views`, the configured views, as Home picks from them
/// ([`crate::config::ReviewQueueConfig::usable_views`]: the built-ins while none is
/// configured or none of them can be used), each once.
pub fn home_view_choices(views: &[QueueView]) -> Vec<String> {
    let config = crate::config::ReviewQueueConfig {
        views: views.to_vec(),
        ..Default::default()
    };
    let mut names: Vec<String> = Vec::new();
    for (view, _) in config.usable_views() {
        let name = view.name.trim().to_string();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// How Settings shows `home_view`: `First view (Needs review)` while it is empty or names
/// no usable view, else the name.
pub fn home_view_label(home_view: &str, views: &[QueueView]) -> String {
    let choices = home_view_choices(views);
    let name = home_view.trim();
    if !name.is_empty() && choices.iter().any(|choice| choice == name) {
        return clipped_line(name, 60);
    }
    match choices.first() {
        Some(first) => format!("First view ({})", clipped_line(first, 60)),
        None => "First view".to_string(),
    }
}

/// The `home_view` after `current` when Settings steps the choice: the first view (empty),
/// then each usable view by name, round again at either end.
pub fn step_home_view(current: &str, views: &[QueueView], forward: bool) -> String {
    let mut choices = vec![String::new()];
    choices.extend(home_view_choices(views));
    let name = current.trim();
    let at = choices
        .iter()
        .position(|choice| choice == name)
        .unwrap_or(0);
    let count = choices.len();
    let next = if forward {
        (at + 1) % count
    } else {
        (at + count - 1) % count
    };
    choices.swap_remove(next)
}

/// Keeps `home_view` naming the same view after one change of the views form, from `before`
/// to `after` (both the configured views): a view edited under another name is followed to
/// it, and a name no view has any more is cleared, so Home shows the first view and no
/// warning is left behind. A view is followed only when it is the one place where the two
/// lists differ: a list replaced as a whole (the built-ins restored) lets the name go rather
/// than hand it to whatever view took its place.
pub fn follow_home_view(home_view: &mut String, before: &[QueueView], after: &[QueueView]) {
    follow(home_view, before, after, false);
}

/// [`follow_home_view`] for a views list copied in whole (a revert or a reset of the views
/// setting), which says nothing about which view became which: a view is followed only when
/// its query stayed and its name is the one difference between the lists.
pub fn keep_home_view(home_view: &mut String, before: &[QueueView], after: &[QueueView]) {
    follow(home_view, before, after, true);
}

fn follow(home_view: &mut String, before: &[QueueView], after: &[QueueView], same_query: bool) {
    let name = home_view.trim().to_string();
    if name.is_empty() {
        return;
    }
    let after_rows = rows(after);
    if after_rows.iter().any(|row| row.name.trim() == name) {
        return;
    }
    let before_rows = rows(before);
    let differ = |a: &ViewRow, b: &ViewRow| {
        a.name.trim() != b.name.trim() || a.query.trim() != b.query.trim()
    };
    let followed = before_rows
        .iter()
        .position(|row| row.name.trim() == name)
        .filter(|_| before_rows.len() == after_rows.len())
        .filter(|&at| {
            before_rows
                .iter()
                .zip(&after_rows)
                .enumerate()
                .all(|(i, (a, b))| i == at || !differ(a, b))
        })
        .filter(|&at| !same_query || before_rows[at].query.trim() == after_rows[at].query.trim())
        .map(|at| after_rows[at].name.trim().to_string());
    *home_view = followed.unwrap_or_default();
}

/// The view being added or edited.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewDraft {
    pub name: String,
    pub query: String,
    /// The place and the name of the view being edited; `None` while adding a new one.
    pub editing: Option<(usize, String)>,
}

impl ViewDraft {
    /// Whether nothing has been typed.
    pub fn is_blank(&self) -> bool {
        self.name.trim().is_empty() && self.query.trim().is_empty()
    }
}

/// What the last action did, or why it was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewNotice {
    pub text: String,
    pub is_error: bool,
}

/// The form's state outside the list: the view being added or edited and what the last action
/// did. The views themselves are the list every action takes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewForm {
    pub draft: ViewDraft,
    /// The draft as it was put into the form, before the reviewer changed it.
    opened: ViewDraft,
    pub notice: Option<ViewNotice>,
}

impl ViewForm {
    /// Starts a new, empty view.
    pub fn begin_add(&mut self) {
        self.open_draft(ViewDraft::default());
    }

    /// Starts a new view from the chosen view's query and the filter line: only its name is
    /// left to type.
    pub fn begin_save_filter(&mut self, view_query: &str, filter: &str) {
        self.open_draft(ViewDraft {
            name: String::new(),
            query: combined_query(view_query, filter),
            editing: None,
        });
        self.notice = None;
    }

    /// Loads the view at `index` of the effective views into the draft.
    pub fn begin_edit(&mut self, views: &[QueueView], index: usize) -> bool {
        let Some(row) = rows(views).into_iter().nth(index) else {
            return self.fail("That view is not there any more.".to_string());
        };
        self.open_draft(ViewDraft {
            name: row.name.clone(),
            query: row.query,
            editing: Some((index, row.name)),
        });
        self.notice = None;
        true
    }

    /// Drops what was typed. The views do not change.
    pub fn clear_draft(&mut self) {
        self.open_draft(ViewDraft::default());
    }

    fn open_draft(&mut self, draft: ViewDraft) {
        self.opened = draft.clone();
        self.draft = draft;
    }

    /// Whether the draft holds something that would be lost with the form: a view that is
    /// being added, or one opened for editing that was changed or is not stored any more.
    pub fn draft_is_unsaved(&self) -> bool {
        let shown = |draft: &ViewDraft| {
            let draft = draft.clone();
            (draft.name, draft.query, draft.editing.is_some())
        };
        !self.draft.is_blank() && shown(&self.draft) != shown(&self.opened)
    }

    /// Heading of the draft: adding, or which view is edited.
    pub fn draft_title(&self) -> String {
        match &self.draft.editing {
            Some((index, name)) if name.trim().is_empty() => format!("Edit view {}", index + 1),
            Some((_, name)) => format!("Edit view {}", clipped_line(name, 40)),
            None => "Add a view".to_string(),
        }
    }

    /// Label of the action that applies the draft.
    pub fn submit_label(&self) -> &'static str {
        if self.draft.editing.is_some() {
            "Update View"
        } else {
            "Add View"
        }
    }

    /// Why the draft's name cannot be used; `None` when it can, and while it is empty.
    pub fn draft_name_problem(&self, views: &[QueueView]) -> Option<String> {
        let name = self.draft.name.trim();
        if name.is_empty() {
            return None;
        }
        name_problem(views, name, self.editing_index())
    }

    /// Why [`ViewForm::submit`] would refuse the draft's name, an empty one included: for a
    /// form that asks for the name before the query.
    pub fn name_refusal(&self, views: &[QueueView]) -> Option<String> {
        let name = self.draft.name.trim();
        if name.is_empty() {
            return Some("Enter a name for the view first.".to_string());
        }
        name_problem(views, name, self.editing_index())
    }

    /// What the draft's query is, as it is typed; `None` while it is empty.
    pub fn draft_query_check(&self) -> Option<QueryCheck> {
        (!self.draft.query.trim().is_empty()).then(|| check_query(&self.draft.query))
    }

    /// Writes the draft into `views`: a new view at the end, or the edited view changed in
    /// place. Refused, with the reason as the notice, when the name or the query cannot be
    /// used. Returns whether `views` changed.
    pub fn submit(&mut self, views: &mut Vec<QueueView>) -> bool {
        let name = self.draft.name.trim().to_string();
        let query = self.draft.query.trim().to_string();
        if let Some(problem) = self.name_refusal(views) {
            return self.fail(problem);
        }
        if let QueryCheck::Problem(problem) = check_query(&query) {
            return self.fail(format!("The query cannot be used: {}", problem.message));
        }
        // The view was edited away under the draft (a removal, Revert or Reset): the draft
        // does not come back as a new view.
        let edited = match self.draft.editing.clone() {
            Some((index, old)) => match rows(views).get(index) {
                Some(row) if row.name == old => Some((index, old)),
                _ => {
                    self.clear_draft();
                    return self.fail(format!(
                        "View {} is no longer in the list.",
                        clipped_line(&old, 60)
                    ));
                }
            },
            None => None,
        };
        let kept = materialize(views);
        let view = QueueView {
            name: name.clone(),
            query,
        };
        let shown = clipped_line(&name, 60);
        let message = match edited {
            Some((index, old)) => {
                views[index] = view;
                if old.trim() == name {
                    format!("Updated view {shown}.")
                } else {
                    format!("Renamed view {} to {shown}.", clipped_line(&old, 60))
                }
            }
            None => {
                views.push(view);
                format!("Added view {shown}.")
            }
        };
        self.clear_draft();
        self.done(with_kept(message, kept))
    }

    /// Removes the view at `index` of the effective views. Removing the last view empties the
    /// list, so the built-in views are shown again. Returns whether `views` changed.
    pub fn remove(&mut self, views: &mut Vec<QueueView>, index: usize) -> bool {
        let Some(row) = rows(views).into_iter().nth(index) else {
            return self.fail("That view is not there any more.".to_string());
        };
        let kept = materialize(views);
        views.remove(index);
        // The view being edited is gone, and with the last one the rows are the built-ins:
        // the draft goes with them, as it does when the built-ins are restored.
        match self.draft.editing.take() {
            Some((at, _)) if at == index || views.is_empty() => self.clear_draft(),
            Some((at, name)) if at > index => self.draft.editing = Some((at - 1, name)),
            other => self.draft.editing = other,
        }
        let message = format!("Removed view {}.", row.display_name());
        if views.is_empty() {
            return self.done(format!(
                "{message} It was the last one, so the built-in views are back."
            ));
        }
        self.done(with_kept(message, kept))
    }

    /// Moves the view at `index` of the effective views `delta` places up (negative) or down.
    /// Returns whether `views` changed; false at either end.
    pub fn move_by(&mut self, views: &mut Vec<QueueView>, index: usize, delta: isize) -> bool {
        let count = rows(views).len();
        let Some(target) = index
            .checked_add_signed(delta)
            .filter(|target| *target < count && index < count)
        else {
            return false;
        };
        let kept = materialize(views);
        views.swap(index, target);
        if let Some((at, _)) = &mut self.draft.editing {
            if *at == index {
                *at = target;
            } else if *at == target {
                *at = index;
            }
        }
        let name = rows(views)[target].display_name();
        let message = format!(
            "Moved view {name} {}.",
            if delta < 0 { "up" } else { "down" }
        );
        self.done(with_kept(message, kept))
    }

    /// Empties the list, so the built-in views are shown again. Returns whether `views`
    /// changed; false while the list is the built-in views already.
    pub fn restore_builtins(&mut self, views: &mut Vec<QueueView>) -> bool {
        if views.is_empty() {
            return self.fail("The built-in views are the ones shown already.".to_string());
        }
        views.clear();
        if self.draft.editing.take().is_some() {
            self.clear_draft();
        }
        self.done("Restored the built-in views.".to_string())
    }

    /// Shows why an action was refused. Returns false, for an action that changed nothing.
    pub fn fail(&mut self, text: String) -> bool {
        self.notice = Some(ViewNotice {
            text,
            is_error: true,
        });
        false
    }

    fn done(&mut self, text: String) -> bool {
        self.notice = Some(ViewNotice {
            text,
            is_error: false,
        });
        true
    }

    fn editing_index(&self) -> Option<usize> {
        self.draft.editing.as_ref().map(|(index, _)| *index)
    }
}

/// Writes the built-in views into an empty list, so a change to it keeps the others. Returns
/// whether it did.
fn materialize(views: &mut Vec<QueueView>) -> bool {
    if views.is_empty() {
        *views = builtin_views();
        true
    } else {
        false
    }
}

fn with_kept(message: String, kept: bool) -> String {
    if kept {
        format!("{message} The built-in views are kept as your own.")
    } else {
        message
    }
}

/// Why `name` cannot be the name of a view, other than the one at `editing`.
fn name_problem(views: &[QueueView], name: &str, editing: Option<usize>) -> Option<String> {
    if name.chars().any(char::is_control) {
        return Some("A view name is one line of text.".to_string());
    }
    let taken = rows(views)
        .iter()
        .any(|row| Some(row.index) != editing && row.name.trim() == name);
    taken.then(|| format!("There is a view called {} already.", clipped_line(name, 60)))
}

/// A change of the views that was saved to `config.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedViews {
    /// The configured views as they were saved: empty for the built-in views.
    pub views: Vec<QueueView>,
    /// The status line: what the form did and where it was saved.
    pub message: String,
}

/// Applies `change` to the views of `config.toml` as it is saved now and writes the file, for
/// a change made outside Settings (the queue's Save as view). Only `[[review_queue.views]]`
/// changes: what this session changed without saving stays unsaved. A file that cannot be read
/// is refused with a sentence and never overwritten.
///
/// `Ok(None)` when `change` changed nothing (the form's notice says why); `Err` with the
/// sentence for the user when the file could not be read or written.
pub fn save_views(
    paths: &ConfigPaths,
    form: &mut ViewForm,
    change: impl FnOnce(&mut ViewForm, &mut Vec<QueueView>) -> bool,
) -> Result<Option<SavedViews>, String> {
    let mut config = paths.load().map_err(|e| {
        let file = paths
            .read_file()
            .map(|file| paths.display(file))
            .unwrap_or_else(|| "The settings file".to_string());
        format!(
            "The views were not saved: {file} cannot be read, and saving would overwrite it. \
             Correct the file, then try again. ({e})"
        )
    })?;
    if !change(form, &mut config.review_queue.views) {
        return Ok(None);
    }
    let saved = paths
        .save(&config)
        .map_err(|e| format!("The views were not saved: the settings could not be saved. ({e})"))?;
    let done = form
        .notice
        .as_ref()
        .map(|notice| notice.text.clone())
        .unwrap_or_default();
    Ok(Some(SavedViews {
        views: config.review_queue.views,
        message: format!("{done} {}", saved.message()).trim().to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::config_paths::{PathEnv, Platform};
    use crate::review_queue::sample::{SAMPLE_LOGIN, SampleQueue, sample_queue};

    fn view(name: &str, query: &str) -> QueueView {
        QueueView {
            name: name.to_string(),
            query: query.to_string(),
        }
    }

    fn names(views: &[QueueView]) -> Vec<&str> {
        views.iter().map(|v| v.name.as_str()).collect()
    }

    fn builtin_names() -> Vec<String> {
        builtin_views().into_iter().map(|v| v.name).collect()
    }

    fn adding(form: &mut ViewForm, name: &str, query: &str) {
        form.begin_add();
        form.draft.name = name.to_string();
        form.draft.query = query.to_string();
    }

    #[test]
    fn home_view_choices_are_the_usable_views_after_the_first_view() {
        let views = vec![
            view("Needs review", "review-requested:@me"),
            view("Broken", "milestone:done"),
            view("Mine", "author:@me"),
        ];
        assert_eq!(home_view_choices(&views), vec!["Needs review", "Mine"]);
        assert_eq!(home_view_label("", &views), "First view (Needs review)");
        assert_eq!(
            home_view_label("Broken", &views),
            "First view (Needs review)"
        );
        assert_eq!(home_view_label("Mine", &views), "Mine");

        assert_eq!(step_home_view("", &views, true), "Needs review");
        assert_eq!(step_home_view("Needs review", &views, true), "Mine");
        assert_eq!(step_home_view("Mine", &views, true), "");
        assert_eq!(step_home_view("", &views, false), "Mine");
        // A name no usable view has steps as the first view does.
        assert_eq!(step_home_view("Broken", &views, true), "Needs review");
        // The built-ins while none are configured, and while none configured can be used, as
        // Home picks from them.
        assert_eq!(home_view_choices(&[]), builtin_names());
        let broken = vec![view("Broken", "milestone:done")];
        assert_eq!(home_view_choices(&broken), builtin_names());
        assert_eq!(home_view_label("", &broken), "First view (Needs review)");
    }

    #[test]
    fn home_filter_is_read_as_a_filter_that_needs_no_source() {
        assert_eq!(check_home_filter("  "), None);
        assert_eq!(check_home_filter("repo:acme/app"), Some(Ok(())));
        assert_eq!(check_home_filter("threads:unresolved"), Some(Ok(())));
        let problem = check_home_filter("milestone:done").unwrap().unwrap_err();
        assert!(
            problem.message.starts_with("Left out, it cannot be read: "),
            "{problem:?}"
        );
        assert_eq!(problem.split("milestone:done").1, "milestone:done");
    }

    #[test]
    fn home_view_follows_a_rename_and_is_cleared_with_its_view() {
        let before = vec![
            view("Needs review", "review-requested:@me"),
            view("Mine", "author:@me"),
        ];

        let mut home = "Mine".to_string();
        let renamed = vec![
            view("Needs review", "review-requested:@me"),
            view("Authored", "author:@me"),
        ];
        follow_home_view(&mut home, &before, &renamed);
        assert_eq!(home, "Authored");

        let mut home = "Mine".to_string();
        let moved = vec![
            view("Mine", "author:@me"),
            view("Needs review", "review-requested:@me"),
        ];
        follow_home_view(&mut home, &before, &moved);
        assert_eq!(home, "Mine");

        let mut home = "Mine".to_string();
        let removed = vec![view("Needs review", "review-requested:@me")];
        follow_home_view(&mut home, &before, &removed);
        assert_eq!(home, "");

        // Back to the built-ins, which have no view of that name.
        let mut home = "Mine".to_string();
        follow_home_view(
            &mut home,
            &[view("Mine", "author:@me"), view("Bugs", "label:bug")],
            &[],
        );
        assert_eq!(home, "Mine", "the built-ins have a Mine too");
        let mut home = "Bugs".to_string();
        follow_home_view(
            &mut home,
            &[view("Mine", "author:@me"), view("Bugs", "label:bug")],
            &[],
        );
        assert_eq!(home, "");

        // Empty stays empty.
        let mut home = String::new();
        follow_home_view(&mut home, &before, &removed);
        assert_eq!(home, "");

        // Six views of one's own put back to the six built-ins: as long a list, but not an
        // edit of the view Home names, which is let go of rather than handed to Re-review.
        let own: Vec<QueueView> = ["A", "Bugs", "C", "D", "E", "F"]
            .iter()
            .map(|name| view(name, "label:bug"))
            .collect();
        assert_eq!(own.len(), rows(&[]).len());
        let mut home = "Bugs".to_string();
        follow_home_view(&mut home, &own, &[]);
        assert_eq!(home, "");
    }

    #[test]
    fn a_views_list_copied_in_whole_follows_only_a_rename() {
        let saved = vec![
            view("Needs review", "review-requested:@me"),
            view("Mine", "author:@me"),
        ];
        // A view added and another removed: the one Home names is not the one saved there.
        let mut home = "Security".to_string();
        let draft = vec![
            view("Needs review", "review-requested:@me"),
            view("Security", "label:security"),
        ];
        keep_home_view(&mut home, &draft, &saved);
        assert_eq!(home, "");
        // A rename taken back: the same view under its saved name.
        let mut home = "Authored".to_string();
        let draft = vec![
            view("Needs review", "review-requested:@me"),
            view("Authored", "author:@me"),
        ];
        keep_home_view(&mut home, &draft, &saved);
        assert_eq!(home, "Mine");
    }

    #[test]
    fn an_empty_list_shows_the_builtin_views() {
        let rows = rows(&[]);
        assert_eq!(
            rows.iter().map(|r| r.name.clone()).collect::<Vec<_>>(),
            builtin_names()
        );
        assert!(rows.iter().all(|r| r.builtin && r.is_usable()));
        assert_eq!(rows[0].summary(), "involvement");
        // Mine (author:@me) is a custom search.
        let mine = rows.iter().find(|r| r.name == "Mine").unwrap();
        assert!(mine.check.is_custom_search());
        assert_eq!(mine.check.sentence(), CUSTOM_SEARCH_NOTE);
        assert!(uses_builtins(&[]));
    }

    #[test]
    fn the_first_edit_keeps_the_builtin_views() {
        let mut views = Vec::new();
        let mut form = ViewForm::default();
        adding(&mut form, "Security", "org:acme label:security");
        assert!(form.submit(&mut views));
        let mut expected = builtin_names();
        expected.push("Security".to_string());
        assert_eq!(names(&views), expected);
        assert_eq!(
            form.notice.as_ref().unwrap().text,
            "Added view Security. The built-in views are kept as your own."
        );
        assert!(form.draft.is_blank());

        // A move or a removal of a built-in view keeps the others too.
        let mut views = Vec::new();
        assert!(form.move_by(&mut views, 0, 1));
        assert_eq!(names(&views)[..2], ["Re-review", "Needs review"]);
        let mut views = Vec::new();
        assert!(form.remove(&mut views, 4));
        assert_eq!(views.len(), 5);
        assert_eq!(
            form.notice.as_ref().unwrap().text,
            "Removed view Mine. The built-in views are kept as your own."
        );
    }

    #[test]
    fn each_operation_changes_the_list() {
        let mut views = vec![view("A", "author:@me"), view("B", "review-requested:@me")];
        let mut form = ViewForm::default();

        // Edit: rename and change the query in place.
        assert!(form.begin_edit(&views, 1));
        assert_eq!(form.draft_title(), "Edit view B");
        assert_eq!(form.submit_label(), "Update View");
        form.draft.name = "Bee".to_string();
        form.draft.query = "review-requested:@me label:bug".to_string();
        assert!(form.submit(&mut views));
        assert_eq!(views[1], view("Bee", "review-requested:@me label:bug"));
        assert_eq!(form.notice.as_ref().unwrap().text, "Renamed view B to Bee.");

        // Updating the query only keeps the name.
        assert!(form.begin_edit(&views, 0));
        form.draft.query = "author:@me is:draft".to_string();
        assert!(form.submit(&mut views));
        assert_eq!(form.notice.as_ref().unwrap().text, "Updated view A.");

        // Move down, then up; not past either end.
        assert!(form.move_by(&mut views, 0, 1));
        assert_eq!(names(&views), ["Bee", "A"]);
        assert_eq!(form.notice.as_ref().unwrap().text, "Moved view A down.");
        assert!(!form.move_by(&mut views, 1, 1));
        assert!(!form.move_by(&mut views, 0, -1));
        assert!(form.move_by(&mut views, 1, -1));
        assert_eq!(names(&views), ["A", "Bee"]);

        // Remove one, then the last: the built-in views are back.
        assert!(form.remove(&mut views, 0));
        assert_eq!(names(&views), ["Bee"]);
        assert!(form.remove(&mut views, 0));
        assert!(views.is_empty());
        assert_eq!(
            form.notice.as_ref().unwrap().text,
            "Removed view Bee. It was the last one, so the built-in views are back."
        );

        // Restore: nothing to do while the built-ins show; otherwise the list empties.
        assert!(!form.restore_builtins(&mut views));
        assert!(form.notice.as_ref().unwrap().is_error);
        views.push(view("A", "author:@me"));
        assert!(form.restore_builtins(&mut views));
        assert!(views.is_empty());
        assert_eq!(
            form.notice.as_ref().unwrap().text,
            "Restored the built-in views."
        );
    }

    #[test]
    fn every_validation_sentence() {
        let views = vec![view("A", "author:@me")];
        let mut form = ViewForm::default();

        // Nothing typed: nothing to say.
        assert_eq!(form.draft_name_problem(&views), None);
        assert_eq!(form.draft_query_check(), None);

        form.draft.name = "A".to_string();
        assert_eq!(
            form.draft_name_problem(&views).as_deref(),
            Some("There is a view called A already.")
        );
        form.draft.name = "two\nlines".to_string();
        assert_eq!(
            form.draft_name_problem(&views).as_deref(),
            Some("A view name is one line of text.")
        );

        // The parser's sentence, with the span of the term it is about.
        form.draft.query = "author:@me milestone:done".to_string();
        let check = form.draft_query_check().unwrap();
        let problem = check.problem().unwrap();
        assert!(problem.message.contains("milestone"), "{}", problem.message);
        assert_eq!(
            problem.split(&form.draft.query),
            ("author:@me ", "milestone:done", "")
        );
        // The planner's sentence: a query that names nothing to list.
        form.draft.query = "-author:@me".to_string();
        let check = form.draft_query_check().unwrap();
        assert!(
            check
                .sentence()
                .starts_with("Say which pull requests to list"),
            "{}",
            check.sentence()
        );
        assert_eq!(check_query("  ").sentence(), "A view needs a query.");
        assert_eq!(
            check_query("review-requested:@me").sentence(),
            INVOLVEMENT_NOTE
        );
        assert_eq!(
            check_query("org:acme label:security").sentence(),
            CUSTOM_SEARCH_NOTE
        );
        // The view of snoozed rows reads what the others hold and asks no host.
        assert_eq!(check_query("is:snoozed"), QueryCheck::Snoozed);
        assert_eq!(check_query("is:snoozed").sentence(), SNOOZED_NOTE);

        // A submit refuses each, says why, and keeps what was typed.
        let mut list = views.clone();
        let mut refused = |name: &str, query: &str, why: &str| {
            let mut form = ViewForm::default();
            adding(&mut form, name, query);
            assert!(!form.submit(&mut list), "{name} {query}");
            let notice = form.notice.clone().unwrap();
            assert!(notice.is_error);
            assert_eq!(notice.text, why);
            assert_eq!(form.draft.query, query);
        };
        refused("", "author:@me", "Enter a name for the view first.");
        refused("A", "author:@me", "There is a view called A already.");
        refused("B", "", "The query cannot be used: A view needs a query.");
        refused(
            "B",
            "is:open",
            "The query cannot be used: \"open\" is not a value for is:. The values are draft, \
             ready, bot and snoozed.",
        );
        assert_eq!(list, views);
    }

    #[test]
    fn a_view_from_the_file_that_does_not_parse_is_a_row_that_can_be_fixed() {
        let mut views = vec![
            view("", "author:@me"),
            view("Broken", "milestone:done"),
            view("Broken", "author:@me"),
        ];
        let listed = rows(&views);
        assert_eq!(listed[0].problems(), ["A view needs a name.".to_string()]);
        assert_eq!(listed[0].display_name(), "View 1");
        assert!(!listed[1].is_usable());
        assert_eq!(listed[1].summary(), "not shown: its query cannot be used");
        assert_eq!(
            listed[2].name_problem.as_deref(),
            Some("The view name \"Broken\" is used more than once.")
        );

        let mut form = ViewForm::default();
        assert!(form.begin_edit(&views, 1));
        form.draft.query = "author:@me label:done".to_string();
        // Its name is the next view's too: the edit is refused until it is another.
        assert!(!form.submit(&mut views));
        assert_eq!(
            form.notice.as_ref().unwrap().text,
            "There is a view called Broken already."
        );
        form.draft.name = "Done".to_string();
        assert!(form.submit(&mut views));
        assert!(rows_ok(&views, 1));
        assert!(rows(&views)[2].name_problem.is_none());
    }

    fn rows_ok(views: &[QueueView], index: usize) -> bool {
        rows(views)[index].is_usable()
    }

    #[test]
    fn a_view_opened_for_editing_is_unsaved_only_once_it_is_changed() {
        let mut views = vec![view("A", "author:@me"), view("B", "author:@me label:x")];
        let mut form = ViewForm::default();
        assert!(!form.draft_is_unsaved());
        assert!(form.begin_edit(&views, 1));
        assert!(!form.draft_is_unsaved());
        // Its place in the list is not part of what was typed.
        assert!(form.move_by(&mut views, 1, -1));
        assert!(form.move_by(&mut views, 0, 1));
        assert!(form.remove(&mut views, 0));
        assert_eq!(form.draft.editing, Some((0, "B".to_string())));
        assert!(!form.draft_is_unsaved());

        form.draft.query.push('y');
        assert!(form.draft_is_unsaved());
        form.clear_draft();
        assert!(!form.draft_is_unsaved());
        form.begin_add();
        form.draft.name = "C".to_string();
        assert!(form.draft_is_unsaved());
    }

    #[test]
    fn an_edit_whose_view_went_away_is_not_added_back() {
        let mut views = vec![view("A", "author:@me"), view("B", "author:@me label:x")];
        let mut form = ViewForm::default();
        assert!(form.begin_edit(&views, 1));
        // Reverted under the draft.
        views[1].name = "C".to_string();
        form.draft.query = "author:@me".to_string();
        assert!(!form.submit(&mut views));
        assert_eq!(
            form.notice.as_ref().unwrap().text,
            "View B is no longer in the list."
        );
        assert_eq!(views.len(), 2);

        // A removal above the edited view keeps the edit on it.
        assert!(form.begin_edit(&views, 1));
        assert!(form.remove(&mut views, 0));
        assert_eq!(form.draft.editing, Some((0, "C".to_string())));
        form.draft.name = "D".to_string();
        assert!(form.submit(&mut views));
        assert_eq!(names(&views), ["D"]);

        // Removing the view being edited drops the draft with it.
        views.push(view("E", "author:@me label:e"));
        assert!(form.begin_edit(&views, 1));
        assert!(form.remove(&mut views, 1));
        assert_eq!(form.draft, ViewDraft::default());
        assert_eq!(names(&views), ["D"]);
    }

    #[test]
    fn a_query_problem_splits_on_character_boundaries() {
        let problem = QueryProblem {
            message: String::new(),
            start: 1,
            end: 99,
        };
        assert_eq!(problem.split("é:x"), ("", "é:x", ""));
        let problem = QueryProblem {
            message: String::new(),
            start: 5,
            end: 2,
        };
        assert_eq!(problem.split("ab"), ("ab", "", ""));
    }

    #[test]
    fn a_custom_search_saved_with_its_filter_keeps_its_rows_without_asking_the_host() {
        use crate::review_queue::sample::sample_clock;
        let mut queue = sample_queue(SampleQueue::Rows);
        let now = sample_clock().now();
        let fresh = std::time::Duration::from_secs(5 * 60);
        let mine = ViewQuery::parse("author:@me").unwrap();
        let filter = ViewQuery::parse("-is:draft").unwrap();
        crate::review_queue::sample::list_mine(&mut queue);
        let shown: Vec<_> = queue
            .rows(&mine, Some(&filter))
            .into_iter()
            .map(|v| (v.row.item.key.clone(), v.uncertain))
            .collect();
        assert!(!shown.is_empty());

        let mut views = Vec::new();
        let mut form = ViewForm::default();
        form.begin_save_filter("author:@me", "-is:draft");
        form.draft.name = "Mine, ready".to_string();
        assert!(form.submit(&mut views));
        let saved = ViewQuery::parse(&views.last().unwrap().query).unwrap();
        assert!(matches!(
            check_query(saved.text()),
            QueryCheck::CustomSearch
        ));
        // Without its own listing the new view shows nothing and asks the host.
        assert!(queue.rows(&saved, None).is_empty());
        assert!(
            queue
                .clone()
                .refresh_request(&saved, now, fresh, false)
                .is_some()
        );

        assert!(queue.copy_search_listing(&mine, &saved));
        let rows: Vec<_> = queue
            .rows(&saved, None)
            .into_iter()
            .map(|v| (v.row.item.key.clone(), v.uncertain))
            .collect();
        assert_eq!(rows, shown);
        assert_eq!(queue.refresh_request(&saved, now, fresh, false), None);
        // An involvement view has no listing of its own to copy.
        let involvement = ViewQuery::parse("review-requested:@me").unwrap();
        let narrower = ViewQuery::parse("review-requested:@me acme").unwrap();
        assert!(!queue.copy_search_listing(&involvement, &narrower));
    }

    #[test]
    fn the_filter_saved_as_a_view_shows_the_rows_that_were_on_screen() {
        let queue = sample_queue(SampleQueue::Rows);
        for (view_query, filter) in [
            ("review-requested:@me", "acme"),
            ("in:queue", "sort:size-asc ci:passing"),
            ("re-review:yes", "-is:draft"),
            ("review-requested:@me sort:repo", "threads:unresolved"),
        ] {
            let view = ViewQuery::parse(view_query).unwrap();
            let filter_query = ViewQuery::parse(filter).unwrap();
            let shown: Vec<_> = queue
                .rows(&view, Some(&filter_query))
                .into_iter()
                .map(|v| (v.row.item.key.clone(), v.uncertain))
                .collect();

            let mut views = Vec::new();
            let mut form = ViewForm::default();
            form.begin_save_filter(view_query, filter);
            assert_eq!(form.draft.query, format!("{view_query} {filter}"));
            form.draft.name = "Saved".to_string();
            assert!(form.submit(&mut views));
            let saved = views.last().unwrap();
            let saved = ViewQuery::parse(&saved.query).unwrap();
            let rows: Vec<_> = queue
                .rows(&saved, None)
                .into_iter()
                .map(|v| (v.row.item.key.clone(), v.uncertain))
                .collect();
            assert_eq!(rows, shown, "{view_query} + {filter}");
        }
        assert!(!SAMPLE_LOGIN.is_empty());
        assert_eq!(combined_query("author:@me", "  "), "author:@me");
        assert_eq!(combined_query(" ", "label:x"), "label:x");
    }

    fn paths_in(dir: &std::path::Path) -> ConfigPaths {
        ConfigPaths::from_env(&PathEnv {
            platform: Platform::Unix,
            xdg_config_home: Some(dir.join("config").into()),
            xdg_state_home: Some(dir.join("state").into()),
            ..PathEnv::default()
        })
    }

    #[test]
    fn saving_writes_only_the_views_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = paths_in(dir.path());
        let mut on_disk = AppConfig::default();
        on_disk.diff.context_lines = 7;
        paths.save(&on_disk).unwrap();

        let mut form = ViewForm::default();
        form.begin_save_filter("review-requested:@me", "repo:acme/app");
        form.draft.name = "App".to_string();
        let saved = save_views(&paths, &mut form, |form, views| form.submit(views))
            .unwrap()
            .unwrap();
        assert_eq!(saved.views.len(), 7);
        assert!(
            saved.message.starts_with("Added view App."),
            "{}",
            saved.message
        );
        assert!(
            saved.message.contains("Saved settings to"),
            "{}",
            saved.message
        );

        let text = std::fs::read_to_string(paths.file().unwrap()).unwrap();
        assert!(text.contains("[[review_queue.views]]"), "{text}");
        let back = paths.load().unwrap();
        assert_eq!(back.diff.context_lines, 7);
        assert_eq!(back.review_queue.views, saved.views);
        assert_eq!(
            back.review_queue.views.last().unwrap(),
            &view("App", "review-requested:@me repo:acme/app")
        );

        // A refused change writes nothing.
        let mut form = ViewForm::default();
        form.draft.name = "App".to_string();
        form.draft.query = "author:@me".to_string();
        assert_eq!(
            save_views(&paths, &mut form, |form, views| form.submit(views)),
            Ok(None)
        );
        assert_eq!(paths.load().unwrap(), back);

        // A file that cannot be read is never overwritten.
        std::fs::write(paths.file().unwrap(), "[diff\n").unwrap();
        let mut form = ViewForm::default();
        form.draft.name = "X".to_string();
        form.draft.query = "author:@me".to_string();
        let error = save_views(&paths, &mut form, |form, views| form.submit(views)).unwrap_err();
        assert!(error.starts_with("The views were not saved:"), "{error}");
        assert_eq!(
            std::fs::read_to_string(paths.file().unwrap()).unwrap(),
            "[diff\n"
        );
    }
}
