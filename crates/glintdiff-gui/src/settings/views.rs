//! Review Queue: whether it is on and how old its list may get, the view Home opens on, and
//! the views, added and edited where they are listed.
//!
//! Rows, sentences and what an action may change come from
//! `glintdiff_core::review_queue::view_settings`, shared with the terminal UI. The views are
//! `[[review_queue.views]]`, one setting: every action changes it at once. While none are
//! configured the list is the built-in views, and the first change keeps them.

use glintdiff_core::config::{MAX_REVIEW_QUEUE_REFRESH_MINUTES, ReviewQueueConfig};
use glintdiff_core::review_queue::filters::Mistake;
use glintdiff_core::review_queue::query::ViewQuery;
use glintdiff_core::review_queue::view_settings::{
    ABOUT, ADD_VIEW, BUILTIN_NOTE, HEADING, HOME_SEARCH_TERMS, HOME_VIEW_HINT, HOME_VIEW_TITLE,
    QUERY_HINT, QueryCheck, RESTORE_BUILTINS, SEARCH_TERMS, ViewForm, ViewRow, follow_home_view,
    home_view_choices, home_view_label, rows, uses_builtins,
};
use glintdiff_core::settings_changes::SettingId;
use rune::{El, Span, Tx, col, row, text};
use rune_kit::{Select, SelectOption, TextInput};

use super::page::{
    Cx, DOWN, EDIT, Group, Line, REMOVE, Row, Tone, UP, about, button, card, card_actions,
    card_field, entries, follow_moved, icon_button, list_notice, note_el, slider, switch_row,
};
use super::text_edit_from;
use crate::AppState;
use crate::filter_ui::{FilterField, mark, mistake_el, with_help, with_list};

/// Key of what the views are, above their list: where Edit views scrolls to.
pub const VIEWS_NOTE_KEY: &str = "settings-views-note";
/// Key of the text input of the name of the view in the card.
pub const VIEW_NAME_INPUT_KEY: &str = "settings-view-name-input";
/// Key of the text input of its query.
pub const VIEW_QUERY_INPUT_KEY: &str = "settings-view-query-input";
/// Key of what the query does, or what is wrong with it.
pub const VIEW_QUERY_CHECK_KEY: &str = "settings-view-query-check";
/// Key of the row of the view Home opens on.
pub const HOME_VIEW_KEY: &str = "settings-home-view";
/// Key of the list that chooses it.
pub const HOME_VIEW_SELECT_KEY: &str = "settings-home-view-select";
/// Key of the button that opens the card.
pub(crate) const ADD_VIEW_KEY: &str = "settings-view-add";

const QUEUE_WORDS: &str =
    "workspace home start page review queue pull requests waiting needs review github on off";
const REFRESH_WORDS: &str =
    "workspace home start page review queue refresh minutes stale interval github";
/// The steps of the refresh interval, in minutes.
const REFRESH_STEPS: [u32; 11] = [
    1,
    2,
    5,
    10,
    15,
    30,
    60,
    120,
    240,
    480,
    MAX_REVIEW_QUEUE_REFRESH_MINUTES,
];

/// The step of [`REFRESH_STEPS`] nearest to `minutes`.
fn refresh_step(minutes: u32) -> usize {
    REFRESH_STEPS
        .iter()
        .enumerate()
        .min_by_key(|(_, step)| step.abs_diff(minutes))
        .map_or(0, |(index, _)| index)
}

fn minutes_label(minutes: u32) -> String {
    if minutes >= 60 && minutes.is_multiple_of(60) {
        format!("{} h", minutes / 60)
    } else {
        format!("{minutes} min")
    }
}

impl AppState {
    /// Does `act` on the configured views and applies what it changed. The view Home opens on
    /// follows a rename and is let go of with its view.
    fn change_views(
        &mut self,
        act: impl FnOnce(&mut ViewForm, &mut ReviewQueueConfig) -> bool,
    ) -> bool {
        let before = &self.app_config.review_queue;
        let mut queue = before.clone();
        let done = act(&mut self.settings.views, &mut queue);
        follow_home_view(&mut queue.home_view, &before.views, &queue.views);
        if done && queue != self.app_config.review_queue {
            return self.change_setting(SettingId::ReviewQueueViews, |c| c.review_queue = queue);
        }
        done
    }

    /// Add view: the card, below the views.
    pub fn add_queue_view(&mut self) {
        self.settings.views.begin_add();
        self.show_view_card();
    }

    /// Edit on a view: the card, in the place of its row.
    pub fn edit_queue_view(&mut self, index: usize) {
        let views = &self.app_config.review_queue.views;
        if self.settings.views.begin_edit(views, index) {
            self.show_view_card();
        }
    }

    fn show_view_card(&mut self) {
        let settings = &mut self.settings;
        settings.views.notice = None;
        settings.view_name = text_edit_from(Some(&settings.views.draft.name));
        settings.view_query = text_edit_from(Some(&settings.views.draft.query));
        settings.view_card = true;
        settings.undo = None;
        self.pending_focus = Some(VIEW_NAME_INPUT_KEY);
        self.queue_view_draft_changed();
    }

    /// The name or the query was typed into: what the view would list now is worked out here,
    /// and never in a frame.
    pub fn queue_view_draft_changed(&mut self) {
        let settings = &mut self.settings;
        settings.views.draft.name = settings.view_name.text.clone();
        settings.views.draft.query = settings.view_query.text.clone();
        // What was said about the text before is not about this one.
        settings.views.notice = None;
        let query = settings.views.draft.query.trim().to_string();
        self.settings.view_preview = self.view_lists_now(&query);
        self.settings.view_mistake = self.view_query_mistake();
    }

    /// The query was typed into, or something was written there for the reader.
    pub(crate) fn view_query_edited(&mut self) {
        self.settings.view_help.typed();
        self.queue_view_draft_changed();
    }

    /// `3 pull requests now, the first is #1203`, from the lists the queue has. `None` when
    /// they do not say: the query cannot be read, or nothing was fetched for it.
    fn view_lists_now(&self, query: &str) -> Option<String> {
        let query = ViewQuery::parse(query).ok()?;
        let count = self.queue.queue.count(&query, None)?;
        let first = self
            .queue
            .queue
            .rows(&query, None)
            .first()
            .map(|shown| shown.row.item.key.reference());
        Some(match (count, first) {
            (0, _) | (_, None) => "No pull request now.".to_string(),
            (1, Some(first)) => format!("1 pull request now: {first}."),
            (n, Some(first)) => format!("{n} pull requests now, the first is {first}."),
        })
    }

    /// Cancel on the card: what is in it goes, and the views stay.
    pub fn close_view_card(&mut self) {
        self.settings.views.clear_draft();
        self.settings.view_name.clear();
        self.settings.view_query.clear();
        self.settings.view_preview = None;
        if std::mem::take(&mut self.settings.view_card) {
            self.pending_focus = Some(ADD_VIEW_KEY);
        }
    }

    /// Add View / Update View: applied, or the card says why not.
    pub fn submit_queue_view(&mut self) {
        self.queue_view_draft_changed();
        if self.change_views(|form, queue| form.submit(&mut queue.views)) {
            self.close_view_card();
        }
    }

    /// Remove on a view. Removing the last one brings the built-in views back. It can be
    /// undone.
    pub fn remove_queue_view(&mut self, index: usize) {
        let editing = self.settings.views.draft.editing.is_some();
        self.with_undo(
            &SettingId::ReviewQueueViews.into(),
            |s| said(&s.settings.views),
            |s| {
                s.change_views(|form, queue| form.remove(&mut queue.views, index));
            },
        );
        self.close_card_of_a_view_that_is_gone(editing);
    }

    /// Up / down on a view: moves it among the views.
    pub fn move_queue_view(&mut self, index: usize, delta: isize) {
        self.change_views(|form, queue| form.move_by(&mut queue.views, index, delta));
    }

    /// The built-in views again. It can be undone.
    pub fn restore_builtin_queue_views(&mut self) {
        let editing = self.settings.views.draft.editing.is_some();
        self.with_undo(
            &SettingId::ReviewQueueViews.into(),
            |s| said(&s.settings.views),
            |s| {
                s.change_views(|form, queue| form.restore_builtins(&mut queue.views));
            },
        );
        self.close_card_of_a_view_that_is_gone(editing);
    }

    fn close_card_of_a_view_that_is_gone(&mut self, was_editing: bool) {
        if was_editing && self.settings.views.draft.editing.is_none() {
            let focus = self.pending_focus;
            self.close_view_card();
            self.pending_focus = focus;
        }
    }

    /// The view Home opens on; empty for the first one.
    pub fn choose_home_view(&mut self, name: &str) {
        self.change_setting(SettingId::ReviewQueueHomeView, |c| {
            c.review_queue.home_view = name.to_string();
        });
    }
}

fn said(form: &ViewForm) -> String {
    form.notice
        .as_ref()
        .map_or_else(String::new, |notice| notice.text.clone())
}

pub(super) fn groups<'a>(cx: &Cx<'a>) -> Vec<Group<'a>> {
    let views = rows(&cx.config().review_queue.views);
    let names: Vec<&str> = views
        .iter()
        .flat_map(|view| [view.name.as_str(), view.query.as_str()])
        .collect();
    let words = format!("{SEARCH_TERMS} add new edit name query {}", names.join(" "));
    vec![
        Group::new(
            "",
            vec![
                switch_row(
                    SettingId::ReviewQueueEnabled,
                    "settings-toggle-review-queue",
                    "Review Queue on Home",
                    "The pull requests that involve you, from the hosts you are signed in to. \
                     Turning it off deletes the saved list and what you snoozed.",
                    QUEUE_WORDS,
                    |c| c.review_queue.enabled,
                    |c, on| c.review_queue.enabled = on,
                ),
                Row::setting(
                    SettingId::ReviewQueueRefresh,
                    "Refresh after",
                    REFRESH_WORDS,
                    refresh,
                ),
                Row::setting(
                    SettingId::ReviewQueueHomeView,
                    HOME_VIEW_TITLE,
                    HOME_SEARCH_TERMS,
                    home_view,
                ),
            ],
        ),
        Group::new(
            "",
            vec![Row::setting(
                SettingId::ReviewQueueViews,
                HEADING,
                words,
                move |cx| view_list(&views, cx),
            )],
        ),
    ]
}

fn refresh(cx: &Cx<'_>) -> El {
    let minutes = cx.config().review_queue.refresh_after_minutes;
    let (control, width) = slider(
        cx,
        SettingId::ReviewQueueRefresh,
        "settings-review-queue-refresh-slider",
        "Refresh after",
        refresh_step(minutes) as f32,
        0.0..=(REFRESH_STEPS.len() - 1) as f32,
        1.0,
        minutes_label(minutes),
        |c, value| {
            let at = (value.round().max(0.0) as usize).min(REFRESH_STEPS.len() - 1);
            c.review_queue.refresh_after_minutes = REFRESH_STEPS[at];
        },
    );
    Line::new("settings-review-queue-refresh", "Refresh after")
        .about("Opening Home asks again once the list is this old. r on Home always asks.")
        .of(SettingId::ReviewQueueRefresh)
        .control(control, width)
        .draw(cx)
}

/// The view Home opens on, chosen from a list.
fn home_view(cx: &Cx<'_>) -> El {
    let queue = &cx.config().review_queue;
    let names = home_view_choices(&queue.views);
    let chosen = if names.iter().any(|name| name == queue.home_view.trim()) {
        queue.home_view.trim()
    } else {
        ""
    };
    let options = std::iter::once(SelectOption::new("", home_view_label("", &queue.views)))
        .chain(names.iter().map(|name| SelectOption::new(name, name)));
    let select = Select::options(HOME_VIEW_SELECT_KEY, options)
        .current(Some(chosen))
        .label(HOME_VIEW_TITLE)
        // `Enter` opens the list, and the arrows are the list's while it is open.
        .press_on_return(true)
        .popup_autofocus(true)
        .open_state(&cx.s.settings.home_select, |st: &mut AppState| {
            &mut st.settings.home_select
        })
        .on_choose(|st: &mut AppState, name, _: &mut Tx| st.choose_home_view(name))
        .build(cx.kit, &mut cx.layer.borrow_mut());
    Line::new(HOME_VIEW_KEY, HOME_VIEW_TITLE)
        .about(HOME_VIEW_HINT)
        .of(SettingId::ReviewQueueHomeView)
        .control(select, 220.0)
        .draw(cx)
}

/// The views: one setting, with a line for each.
fn view_list(views: &[ViewRow], cx: &Cx<'_>) -> El {
    let configured = &cx.config().review_queue.views;
    let form = &cx.s.settings.views;
    let open = cx.s.settings.view_card;
    let edited = form
        .draft
        .editing
        .as_ref()
        .map(|(index, _)| *index)
        .filter(|_| open);
    let last = views.len().saturating_sub(1);
    let mut lines: Vec<El> = views
        .iter()
        .map(|view| {
            if edited == Some(view.index) {
                view_card(cx)
            } else {
                view_row(view, last, cx)
            }
        })
        .collect();
    if open && edited.is_none_or(|index| index > last) {
        lines.push(view_card(cx));
    }
    let mut line = Line::new("settings-views-list", HEADING)
        .of(SettingId::ReviewQueueViews)
        .control(
            button(ADD_VIEW_KEY, ADD_VIEW, cx, |st: &mut AppState| {
                st.add_queue_view()
            }),
            90.0,
        )
        .under(about(VIEWS_NOTE_KEY, &ABOUT.join(" "), cx).py(0.0));
    let notice = form
        .notice
        .as_ref()
        // The card says itself what is wrong with it.
        .filter(|notice| !(open && notice.is_error))
        .map(|notice| (notice.text.as_str(), notice.is_error));
    if let Some(notice) = list_notice(
        cx,
        SettingId::ReviewQueueViews,
        "settings-views-notice",
        notice,
    ) {
        line = line.under(notice);
    }
    line = line.under(entries("settings-views-list-rows", lines, cx));
    if uses_builtins(configured) {
        line = line.under(note_el(
            "settings-views-builtin",
            BUILTIN_NOTE,
            Tone::Quiet,
            cx,
        ));
    } else {
        line = line.under(row().child(button(
            "settings-views-restore",
            RESTORE_BUILTINS,
            cx,
            |st: &mut AppState| st.restore_builtin_queue_views(),
        )));
    }
    line.draw(cx)
}

/// One view: its name, its query, how many it lists now, and what is wrong with it.
fn view_row(view: &ViewRow, last: usize, cx: &Cx<'_>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    let index = view.index;
    let key = format!("settings-view-{index}");
    let usable = view.is_usable() && view.name_problem.is_none();
    let mut words = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    text(view.display_name())
                        .key(format!("{key}-name"))
                        .truncate()
                        .min_w(0.0)
                        .font(theme.ui_semibold(kit))
                        .color(if usable { theme.ink } else { theme.muted }),
                )
                .child(
                    text(view.summary())
                        .key(format!("{key}-summary"))
                        .truncate()
                        .min_w(0.0)
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
        )
        .child(
            text(view.query.clone())
                .key(format!("{key}-query"))
                .w_full()
                .truncate()
                .font(theme.mono_small(kit))
                .color(theme.ink_secondary),
        );
    for (i, problem) in view.problems().into_iter().enumerate() {
        words = words.child(note_el(
            &format!("{key}-problem-{i}"),
            &problem,
            Tone::Problem,
            cx,
        ));
    }
    let name = view.display_name();
    let mut controls = row().gap(4.0).center_y();
    if let Some(count) = cx.s.queue_view_count(&view.name) {
        controls = controls.child(
            text(match count {
                0 => "none".to_string(),
                n => n.to_string(),
            })
            .key(format!("{key}-count"))
            .px(6.0)
            .font(theme.small(kit))
            .color(theme.muted),
        );
    }
    if index > 0 {
        controls = controls.child(icon_button(
            format!("{key}-up"),
            format!("Move {name} up"),
            &UP,
            cx,
            move |st: &mut AppState, tx: &mut Tx| {
                st.move_queue_view(index, -1);
                follow_moved(tx, |i| format!("settings-view-{i}"), index, -1, last);
            },
        ));
    }
    if index < last {
        controls = controls.child(icon_button(
            format!("{key}-down"),
            format!("Move {name} down"),
            &DOWN,
            cx,
            move |st: &mut AppState, tx: &mut Tx| {
                st.move_queue_view(index, 1);
                follow_moved(tx, |i| format!("settings-view-{i}"), index, 1, last);
            },
        ));
    }
    let controls = controls
        .child(icon_button(
            format!("{key}-edit"),
            format!("Edit {name}"),
            &EDIT,
            cx,
            move |st: &mut AppState| st.edit_queue_view(index),
        ))
        .child(icon_button(
            format!("{key}-remove"),
            format!("Remove {name}"),
            &REMOVE,
            cx,
            move |st: &mut AppState| st.remove_queue_view(index),
        ));
    row()
        .key(key)
        .w_full()
        .py(9.0)
        .gap(10.0)
        .center_y()
        .child(words)
        .child(controls)
}

/// What the query in the card does, or what is wrong with it, with the term it is about
/// marked; and what it lists now.
fn query_check(cx: &Cx<'_>, check: Option<&QueryCheck>, mistake: Option<&Mistake>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    let Some(check) = check.filter(|check| check.problem().is_none() || mistake.is_some()) else {
        return note_el(VIEW_QUERY_CHECK_KEY, QUERY_HINT, Tone::Quiet, cx);
    };
    let mut out = col().w_full().gap(3.0);
    if let Some(problem) = check.problem() {
        let (before, marked, after) = problem.split(&cx.s.settings.views.draft.query);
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
                    .wrap_anywhere()
                    .font(theme.mono_small(kit))
                    .color(theme.ink_secondary),
            );
        }
    }
    if let Some(now) = &cx.s.settings.view_preview {
        out = out.child(note_el("settings-view-preview", now, Tone::Good, cx));
    }
    match mistake {
        Some(mistake) => out.child(mistake_el(
            mistake,
            FilterField::View,
            VIEW_QUERY_CHECK_KEY,
            theme,
            kit,
        )),
        None => out.child(note_el(
            VIEW_QUERY_CHECK_KEY,
            check.sentence(),
            Tone::Quiet,
            cx,
        )),
    }
}

/// The view being added or edited: its name and query, and what it lists.
fn view_card(cx: &Cx<'_>) -> El {
    let (theme, kit) = (cx.theme, cx.kit);
    let form = &cx.s.settings.views;
    let check = form.draft_query_check();
    let mistake =
        cx.s.said_mistake(FilterField::View, cx.s.settings.view_mistake.as_ref());
    let name_problem = form
        .draft_name_problem(&cx.config().review_queue.views)
        .or_else(|| {
            form.notice
                .as_ref()
                .filter(|notice| notice.is_error)
                .map(|notice| notice.text.clone())
        });
    let name = TextInput::new(&cx.s.settings.view_name)
        .label("View name")
        .placeholder("Security")
        .width(Some(260.0))
        .on_edit(|st: &mut AppState| &mut st.settings.view_name)
        .on_change(|st: &mut AppState, _| {
            st.settings.views.notice = None;
            st.queue_view_draft_changed();
        })
        .on_submit(|st: &mut AppState, _| st.submit_queue_view())
        .build(kit)
        .key(VIEW_NAME_INPUT_KEY);
    let query = with_list(
        TextInput::new(&cx.s.settings.view_query)
            .label("View query")
            .placeholder("review-requested:@me label:security")
            .width(None)
            .invalid(mistake.is_some())
            .decorations(
                mistake
                    .map(|mistake| mark(mistake, theme))
                    .into_iter()
                    .collect::<Vec<_>>(),
            )
            .on_edit(|st: &mut AppState| &mut st.settings.view_query)
            .on_change(|st: &mut AppState, _| st.view_query_edited())
            .on_submit(|st: &mut AppState, _| st.submit_queue_view()),
        FilterField::View,
        cx.s,
    )
    .build(kit)
    .key(VIEW_QUERY_INPUT_KEY);
    let query = with_help(col().w_full(), FilterField::View).child(query);
    let title = form.draft_title();
    card("settings-view-card", &title, cx)
        .child(
            text(title.clone())
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(card_field("Name", name, cx))
        .child(card_field("Shows", query, cx))
        .child(query_check(cx, check.as_ref(), mistake))
        .child(card_actions(
            cx,
            "settings-view",
            name_problem.map(|problem| (problem, Tone::Problem)),
            form.submit_label(),
            AppState::close_view_card,
            AppState::submit_queue_view,
        ))
}
