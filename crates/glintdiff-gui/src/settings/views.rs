//! Review Queue section of the desktop Settings dialog: the queue's switch and refresh
//! interval, Home's Suggested reviews and the views.
//!
//! Rows, sentences and what an action may change come from
//! `glintdiff_core::review_queue::view_settings`, shared with the terminal UI. The views are
//! `[[review_queue.views]]` of the Settings draft: every action here changes the draft, Save
//! writes it, Cancel drops it, and Revert / Reset put the whole list back. While none are
//! configured the list is the built-in views, and the first change keeps them.

use glintdiff_core::review_queue::QueueView;
use glintdiff_core::review_queue::view_settings::{
    ABOUT, BUILTIN_NOTE, HEADING, HOME_FILTER_EMPTY, HOME_FILTER_HINT, HOME_FILTER_READ,
    HOME_FILTER_TITLE, HOME_HEADING, HOME_SEARCH_TERMS, HOME_SHOW_HINT, HOME_SHOW_TITLE,
    HOME_VIEW_HINT, HOME_VIEW_TITLE, QUERY_HINT, QueryCheck, RESTORE_BUILTINS, SEARCH_TERMS,
    ViewRow, check_home_filter, follow_home_view, home_view_label, rows, step_home_view,
    uses_builtins,
};
use glintdiff_core::settings_changes::SettingId;
use rune::{El, Span, col, el, row, text};
use rune_kit::{Kit, Switch, TextInput};

use super::{
    Marks, review_queue_group, setting_row, setting_row_stacked, settings_group, small_btn,
    text_edit_from,
};
use crate::AppState;
use crate::theme::GuiTheme;

/// Key of what the views are, above their list: where Edit views scrolls to.
pub const VIEWS_NOTE_KEY: &str = "settings-views-note";
/// Key of the text input of the draft view's name.
pub const VIEW_NAME_INPUT_KEY: &str = "settings-view-name-input";
/// Key of the text input of the draft view's query.
pub const VIEW_QUERY_INPUT_KEY: &str = "settings-view-query-input";
/// Key of what the draft's query does, or what is wrong with it.
pub const VIEW_QUERY_CHECK_KEY: &str = "settings-view-query-check";
/// Key of the row of the switch that shows or hides Home's Suggested reviews.
pub const HOME_SUGGESTIONS_KEY: &str = "settings-home-suggestions";
/// Key of the row of the view Suggested reviews come from.
pub const HOME_VIEW_KEY: &str = "settings-home-view";
/// Key of the name of that view as the row shows it.
pub const HOME_VIEW_LABEL_KEY: &str = "settings-home-view-label";
/// Key of the row of their filter.
pub const HOME_FILTER_KEY: &str = "settings-home-filter";
/// Key of what that filter does, or why it is left out.
pub const HOME_FILTER_CHECK_KEY: &str = "settings-home-filter-check";

impl AppState {
    /// Starts the section afresh when Settings opens: no draft and no notice.
    pub fn open_queue_views(&mut self) {
        self.settings.views = Default::default();
        self.settings.view_name = Default::default();
        self.settings.view_query = Default::default();
    }

    /// The name or the query input of the draft changed.
    pub fn queue_view_draft_changed(&mut self) {
        let settings = &mut self.settings;
        settings.views.draft.name = settings.view_name.text.clone();
        settings.views.draft.query = settings.view_query.text.clone();
    }

    /// Add View / Update View: writes the draft into the Settings draft, or says why not.
    pub fn submit_queue_view(&mut self) {
        self.queue_view_draft_changed();
        let before = self.settings.draft.review_queue.views.clone();
        let settings = &mut self.settings;
        if settings
            .views
            .submit(&mut settings.draft.review_queue.views)
        {
            settings.view_name = Default::default();
            settings.view_query = Default::default();
        }
        self.views_changed_from(&before);
    }

    /// Edit on a view: loads it into the draft.
    pub fn edit_queue_view(&mut self, index: usize) {
        let settings = &mut self.settings;
        if settings
            .views
            .begin_edit(&settings.draft.review_queue.views, index)
        {
            settings.view_name = text_edit_from(Some(&settings.views.draft.name));
            settings.view_query = text_edit_from(Some(&settings.views.draft.query));
        }
    }

    /// Clear / Cancel Edit: drops the draft. The views do not change.
    pub fn clear_queue_view_draft(&mut self) {
        self.settings.views.clear_draft();
        self.settings.view_name = Default::default();
        self.settings.view_query = Default::default();
    }

    /// Remove on a view. Removing the last one brings the built-in views back.
    pub fn remove_queue_view(&mut self, index: usize) {
        let before = self.settings.draft.review_queue.views.clone();
        let settings = &mut self.settings;
        let editing = settings.views.draft.editing.is_some();
        settings
            .views
            .remove(&mut settings.draft.review_queue.views, index);
        // The view being edited went with it, and the draft with the view.
        if editing && settings.views.draft.editing.is_none() {
            settings.view_name = Default::default();
            settings.view_query = Default::default();
        }
        self.views_changed_from(&before);
    }

    /// ↑ / ↓ on a view: moves it among the views.
    pub fn move_queue_view(&mut self, index: usize, delta: isize) {
        let settings = &mut self.settings;
        settings
            .views
            .move_by(&mut settings.draft.review_queue.views, index, delta);
        self.revalidate_settings();
    }

    /// Restore built-in views: empties the draft's list.
    pub fn restore_builtin_queue_views(&mut self) {
        let before = self.settings.draft.review_queue.views.clone();
        let settings = &mut self.settings;
        if settings
            .views
            .restore_builtins(&mut settings.draft.review_queue.views)
        {
            settings.view_name = Default::default();
            settings.view_query = Default::default();
        }
        self.views_changed_from(&before);
    }

    /// The views of the draft changed from `before`: the view Suggested reviews come from
    /// follows a rename and is let go of with its view.
    fn views_changed_from(&mut self, before: &[QueueView]) {
        let queue = &mut self.settings.draft.review_queue;
        follow_home_view(&mut queue.home_view, before, &queue.views);
        self.revalidate_settings();
    }

    /// The switch that shows or hides Home's Suggested reviews.
    pub fn toggle_home_suggestions(&mut self) {
        let queue = &mut self.settings.draft.review_queue;
        queue.home_suggestions = !queue.home_suggestions;
        self.revalidate_settings();
    }

    /// ‹ / › of the view Suggested reviews come from: the first view, then each usable view.
    pub fn step_home_view(&mut self, forward: bool) {
        let queue = &mut self.settings.draft.review_queue;
        queue.home_view = step_home_view(&queue.home_view, &queue.views, forward);
        self.revalidate_settings();
    }

    /// The filter of Suggested reviews was typed in.
    pub fn home_filter_edited(&mut self) {
        self.settings.draft.review_queue.home_filter =
            self.settings.home_filter.text.trim().to_string();
        self.revalidate_settings();
    }
}

/// Search text of the views as one setting.
fn list_haystack(rows: &[ViewRow]) -> String {
    let words: Vec<&str> = rows
        .iter()
        .flat_map(|row| [row.name.as_str(), row.query.as_str()])
        .collect();
    format!("{SEARCH_TERMS} {}", words.join(" "))
}

/// Search text of the add and edit form.
fn add_haystack() -> String {
    format!("{SEARCH_TERMS} add new edit name query")
}

/// The settings of Home's Suggested reviews, each with what a search finds it by.
fn home_settings() -> [(SettingId, String); 3] {
    [
        (
            SettingId::ReviewQueueHomeSuggestions,
            format!("{HOME_SEARCH_TERMS} show hide {HOME_SHOW_TITLE}"),
        ),
        (
            SettingId::ReviewQueueHomeView,
            format!("{HOME_SEARCH_TERMS} {HOME_VIEW_TITLE}"),
        ),
        (
            SettingId::ReviewQueueHomeFilter,
            format!("{HOME_SEARCH_TERMS} {HOME_FILTER_TITLE} query"),
        ),
    ]
}

/// Number of rows of the section that pass the search: Home's settings, the views as one
/// setting, and the add form.
pub(crate) fn match_count(s: &AppState, marks: &Marks<'_>, query: &str) -> usize {
    let all = rows(&s.settings.draft.review_queue.views);
    let home = home_settings()
        .iter()
        .filter(|(id, haystack)| marks.shows(*id, query, haystack))
        .count();
    home + usize::from(marks.shows(SettingId::ReviewQueueViews, query, &list_haystack(&all)))
        + usize::from(marks.shows_extra(query, &add_haystack()))
}

/// Appends the section: the views with their controls and change mark, what a view is and
/// what the last action did, and the add and edit form.
pub(crate) fn append_views_groups(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    query: &str,
    marks: &Marks<'_>,
    mut body: El,
) -> El {
    let views = &s.settings.draft.review_queue.views;
    let all = rows(views);
    let show_list = marks.shows(SettingId::ReviewQueueViews, query, &list_haystack(&all));
    let show_add = marks.shows_extra(query, &add_haystack());

    // 0. The queue itself: on or off, and how old its list may get.
    if let Some(group) = review_queue_group(s, theme, kit, query, marks) {
        body = body.child(group);
    }

    // 1. Home's Suggested reviews: which view and filter, or none at all.
    let home_rows = home_rows(s, theme, kit, query, marks);
    if !home_rows.is_empty() {
        body = body.child(settings_group(HOME_HEADING, home_rows, theme, kit));
    }

    // 2. The views: one setting, marked as a whole when it changed.
    if show_list {
        let mut note = col()
            .key(VIEWS_NOTE_KEY)
            .w_full()
            .px(14.0)
            .py(11.0)
            .gap(4.0)
            .child(
                text(ABOUT.join(" "))
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.muted),
            );
        if uses_builtins(views) {
            note = note.child(
                text(BUILTIN_NOTE)
                    .key("settings-views-builtin")
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.ink_secondary),
            );
        }
        if let Some(notice) = &s.settings.views.notice {
            note = note.child(
                text(format!(
                    "{} {}",
                    if notice.is_error { "✗" } else { "✓" },
                    notice.text
                ))
                .key("settings-views-notice")
                .wrap()
                .font(theme.small(kit))
                .color(if notice.is_error {
                    theme.crit
                } else {
                    theme.good
                }),
            );
        }
        let mut list = col().key("settings-views-list-rows").w_full();
        let last = all.len().saturating_sub(1);
        for (position, view) in all.iter().enumerate() {
            if position > 0 {
                list = list.child(el().w_full().h(1.0).fill(theme.border_subtle.alpha(0.7)));
            }
            list = list.child(view_row(view, position, last, theme, kit));
        }
        let restore = row()
            .key("settings-views-restore-row")
            .w_full()
            .px(14.0)
            .py(9.0)
            .gap(8.0)
            .center_y()
            .child(
                text(if uses_builtins(views) {
                    "The built-in views are the ones shown."
                } else {
                    "Your views replace the built-in ones."
                })
                .grow(1.0)
                .font(theme.small(kit))
                .color(theme.muted),
            );
        let restore = if uses_builtins(views) {
            restore
        } else {
            restore.child(small_btn(
                "settings-views-restore",
                RESTORE_BUILTINS,
                theme,
                kit,
                |st| st.restore_builtin_queue_views(),
            ))
        };
        let list = col()
            .w_full()
            .child(list)
            .child(el().w_full().h(1.0).fill(theme.border_subtle.alpha(0.7)))
            .child(restore);
        let marked = marks.wrap(
            SettingId::ReviewQueueViews,
            "settings-views-list",
            theme,
            kit,
            list,
        );
        body = body.child(settings_group(HEADING, vec![note, marked], theme, kit));
    }

    // 3. The view being added or edited.
    if show_add {
        body = body.child(settings_group(
            &s.settings.views.draft_title(),
            draft_rows(s, theme, kit),
            theme,
            kit,
        ));
    }
    body
}

/// The rows of Home's Suggested reviews that pass the search: shown or not, their view, and
/// their filter with what it does.
fn home_rows(s: &AppState, theme: &GuiTheme, kit: &Kit, query: &str, marks: &Marks<'_>) -> Vec<El> {
    let queue = &s.settings.draft.review_queue;
    let [show, view, filter] = home_settings();
    let mut out = Vec::new();
    if marks.shows(show.0, query, &show.1) {
        let sw = Switch::new(queue.home_suggestions)
            .label(HOME_SHOW_TITLE)
            .hide_label()
            .on_toggle(|st: &mut AppState| st.toggle_home_suggestions())
            .build(kit);
        out.push(marks.wrap(
            show.0,
            HOME_SUGGESTIONS_KEY,
            theme,
            kit,
            setting_row(
                HOME_SUGGESTIONS_KEY,
                HOME_SHOW_TITLE,
                HOME_SHOW_HINT,
                sw,
                theme,
                kit,
            ),
        ));
    }
    if marks.shows(view.0, query, &view.1) {
        let control = row()
            .gap(8.0)
            .center_y()
            .child(small_btn(
                "settings-home-view-prev",
                "‹",
                theme,
                kit,
                |st| st.step_home_view(false),
            ))
            .child(
                text(home_view_label(&queue.home_view, &queue.views))
                    .key(HOME_VIEW_LABEL_KEY)
                    .font(theme.small(kit))
                    .color(theme.ink),
            )
            .child(small_btn(
                "settings-home-view-next",
                "›",
                theme,
                kit,
                |st| st.step_home_view(true),
            ));
        out.push(marks.wrap(
            view.0,
            HOME_VIEW_KEY,
            theme,
            kit,
            setting_row(
                HOME_VIEW_KEY,
                HOME_VIEW_TITLE,
                HOME_VIEW_HINT,
                control,
                theme,
                kit,
            ),
        ));
    }
    if marks.shows(filter.0, query, &filter.1) {
        let input = TextInput::new(&s.settings.home_filter)
            .label("Filter of Suggested reviews")
            .placeholder("repo:acme/app ci:passing")
            .width(None)
            .invalid(matches!(
                check_home_filter(&queue.home_filter),
                Some(Err(_))
            ))
            .on_edit(|st: &mut AppState| &mut st.settings.home_filter)
            .on_change(|st: &mut AppState, _| st.home_filter_edited())
            .build(kit);
        let check = match check_home_filter(&queue.home_filter) {
            None => text(HOME_FILTER_EMPTY).color(theme.muted),
            Some(Ok(())) => text(HOME_FILTER_READ).color(theme.muted),
            Some(Err(problem)) => text(problem.message).color(theme.crit),
        }
        .key(HOME_FILTER_CHECK_KEY)
        .wrap()
        .font(theme.small(kit));
        out.push(marks.wrap(
            filter.0,
            HOME_FILTER_KEY,
            theme,
            kit,
            setting_row_stacked(
                HOME_FILTER_KEY,
                HOME_FILTER_TITLE,
                HOME_FILTER_HINT,
                col().w_full().px(6.0).gap(4.0).child(input).child(check),
                theme,
                kit,
            ),
        ));
    }
    out
}

/// One view: its name and kind, its query, and what is wrong with it; then up, down, Edit
/// and Remove.
fn view_row(view: &ViewRow, position: usize, last: usize, theme: &GuiTheme, kit: &Kit) -> El {
    let key = format!("settings-view-{}", view.index);
    let index = view.index;
    let usable = view.is_usable() && view.name_problem.is_none();
    let mut title = col().grow(1.0).min_w(0.0).gap(2.0).child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                text(view.display_name())
                    .key(format!("{key}-name"))
                    .truncate()
                    .font(theme.ui_semibold(kit))
                    .color(if usable { theme.ink } else { theme.muted }),
            )
            .child(
                text(view.summary())
                    .key(format!("{key}-summary"))
                    .truncate()
                    .font(theme.small(kit))
                    .color(if view.check.is_custom_search() {
                        theme.info
                    } else {
                        theme.muted
                    }),
            ),
    );
    title = title.child(
        text(view.query.clone())
            .key(format!("{key}-query"))
            .truncate()
            .font(theme.mono_small(kit))
            .color(theme.ink_secondary),
    );
    for (i, problem) in view.problems().into_iter().enumerate() {
        title = title.child(
            text(format!("! {problem}"))
                .key(format!("{key}-problem-{i}"))
                .wrap()
                .font(theme.small(kit))
                .color(theme.crit),
        );
    }
    let mut controls = row().gap(6.0).center_y();
    if position > 0 {
        controls = controls.child(small_btn(
            format!("{key}-up"),
            "↑",
            theme,
            kit,
            move |st| st.move_queue_view(index, -1),
        ));
    }
    if position < last {
        controls = controls.child(small_btn(
            format!("{key}-down"),
            "↓",
            theme,
            kit,
            move |st| st.move_queue_view(index, 1),
        ));
    }
    controls = controls
        .child(small_btn(
            format!("{key}-edit"),
            "Edit",
            theme,
            kit,
            move |st| st.edit_queue_view(index),
        ))
        .child(small_btn(
            format!("{key}-remove"),
            "Remove",
            theme,
            kit,
            move |st| st.remove_queue_view(index),
        ));
    row()
        .key(key)
        .w_full()
        .px(14.0)
        .py(9.0)
        .gap(10.0)
        .center_y()
        .child(title)
        .child(controls)
}

/// The query as typed, with the term a problem is about marked, and what it does or what is
/// wrong with it.
fn query_check_el(query: &str, check: Option<&QueryCheck>, theme: &GuiTheme, kit: &Kit) -> El {
    let Some(check) = check else {
        return text(QUERY_HINT)
            .key(VIEW_QUERY_CHECK_KEY)
            .wrap()
            .font(theme.small(kit))
            .color(theme.muted);
    };
    let sentence = match check {
        QueryCheck::Problem(_) => text(check.sentence().to_string()).color(theme.crit),
        QueryCheck::CustomSearch => text(check.sentence().to_string()).color(theme.info),
        QueryCheck::Involvement | QueryCheck::Snoozed => {
            text(check.sentence().to_string()).color(theme.muted)
        }
    }
    .key(VIEW_QUERY_CHECK_KEY)
    .wrap()
    .font(theme.small(kit));
    let mut out = col().w_full().gap(3.0);
    if let Some(problem) = check.problem() {
        let (before, marked, after) = problem.split(query);
        if !marked.is_empty() {
            let start = before.len();
            let mark = Span {
                underline: Some(theme.crit),
                ..Span::new(start, start + marked.len())
                    .color(theme.crit)
                    .bold()
            };
            out = out.child(
                text(format!("{before}{marked}{after}"))
                    .key("settings-view-query-marked")
                    .spans(vec![mark])
                    .wrap()
                    .font(theme.mono_small(kit))
                    .color(theme.ink_secondary),
            );
        }
    }
    out.child(sentence)
}

/// The add and edit form: name and query, what the query does, then the action with what is
/// wrong with the name.
fn draft_rows(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Vec<El> {
    let form = &s.settings.views;
    let views = &s.settings.draft.review_queue.views;

    let name_input = TextInput::new(&s.settings.view_name)
        .label("View name")
        .placeholder("Security")
        .width(Some(260.0))
        .on_edit(|st: &mut AppState| &mut st.settings.view_name)
        .on_change(|st: &mut AppState, _| st.queue_view_draft_changed())
        .on_submit(|st: &mut AppState, _| st.submit_queue_view())
        .build(kit)
        .key(VIEW_NAME_INPUT_KEY);

    let check = form.draft_query_check();
    let query_input = TextInput::new(&s.settings.view_query)
        .label("View query")
        .placeholder("review-requested:@me label:security")
        .width(None)
        .invalid(
            check
                .as_ref()
                .is_some_and(|check| check.problem().is_some()),
        )
        .on_edit(|st: &mut AppState| &mut st.settings.view_query)
        .on_change(|st: &mut AppState, _| st.queue_view_draft_changed())
        .on_submit(|st: &mut AppState, _| st.submit_queue_view())
        .build(kit)
        .key(VIEW_QUERY_INPUT_KEY);

    let message = match form.draft_name_problem(views) {
        Some(problem) => text(problem).color(theme.crit),
        None => text("").color(theme.muted),
    }
    .key("settings-view-draft-message")
    .grow(1.0)
    .wrap()
    .font(theme.small(kit));

    let mut actions = row()
        .key("settings-view-actions")
        .w_full()
        .px(14.0)
        .py(11.0)
        .gap(8.0)
        .center_y()
        .child(small_btn(
            "settings-view-submit",
            form.submit_label(),
            theme,
            kit,
            |st| st.submit_queue_view(),
        ));
    if !form.draft.is_blank() || form.draft.editing.is_some() {
        actions = actions.child(small_btn(
            "settings-view-clear",
            if form.draft.editing.is_some() {
                "Cancel Edit"
            } else {
                "Clear"
            },
            theme,
            kit,
            |st| st.clear_queue_view_draft(),
        ));
    }
    actions = actions.child(message);

    vec![
        setting_row(
            "settings-view-name",
            "Name",
            "The tab's name; no two views share one",
            name_input,
            theme,
            kit,
        ),
        setting_row_stacked(
            "settings-view-query",
            "Query",
            "Qualifiers such as review-requested:@me, author:@me, repo:, label:, ci:, sort:",
            query_input,
            theme,
            kit,
        ),
        row()
            .key("settings-view-query-note")
            .w_full()
            .px(14.0)
            .py(9.0)
            .child(query_check_el(
                &form.draft.query,
                check.as_ref(),
                theme,
                kit,
            )),
        actions,
    ]
}
