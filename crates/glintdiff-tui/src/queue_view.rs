//! The Review Queue in the terminal: the overlay over a review (`Q`) and the full-screen picker
//! of `glintdiff queue`, which draw the same [`QueuePanel`] with the same keys.
//!
//! Every row, count, order and sentence about a row comes from `glintdiff_core::review_queue`:
//! [`ReviewQueue::rows`] filters and sorts, [`ReviewQueue::count`] counts, and
//! [`glintdiff_core::review_queue::text`] words the facts. The panel keeps only what a frontend
//! keeps: the selected view, the filter typed, the cursor, and what is being looked up.
//!
//! The panel touches no network, file or provider. [`QueuePanel::handle`] answers a message with
//! [`QueueEffect`]s, and the runtime (or the picker loop) starts runs, reads the recent
//! repositories, looks a clone up and saves the snapshot and the snoozes.
//!
//! The selected pull request's details are beside the rows on a wide terminal and below them
//! on a narrow one (`p` hides and shows them, `Tab` gives them the keyboard to scroll). They
//! are read from the host alone, through `glintdiff_core::review_queue::detail`: the panel keeps
//! the [`DetailCache`], asks for a row with [`QueueEffect::ReadDetail`] when the cache wants
//! it, and builds the [`DetailView`] it draws when the selection, the rows or an answer change.
//!
//! Snoozing (`z`, then until it changes or until tomorrow) and bringing a row back (`u`) change
//! the queue in memory and ask for [`QueueEffect::SaveSnoozes`]; neither asks a host. "Next in
//! Review Queue" ([`QueuePanel::next_in_queue`], `N` in a review) opens the row after the one
//! last opened from the queue, in the view it was opened from, through the same lookup as
//! `Enter`.

use std::cell::Cell;
use std::path::PathBuf;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use glintdiff_core::comment_time::Clock;
use glintdiff_core::config::{AppConfig, ReviewQueueConfig};
use glintdiff_core::pull_request::PullRequestKey;
use glintdiff_core::review_queue::detail::{DetailAnswer, DetailCache, DetailRequest, DetailView};
use glintdiff_core::review_queue::filters::{Listed, Written};
use glintdiff_core::review_queue::query::{Source, ViewQuery};
use glintdiff_core::review_queue::run::{LocalRequest, QueueEvent, QueueRequest};
use glintdiff_core::review_queue::text::{
    CHANGED_SINCE_OPENED, HELD_VIEW_REFRESH_NOTE, ci_badge, clipped_line, next_sentence,
    nothing_next_sentence, one_line, second_line, size_text, snoozed_sentence, threads_text,
    unsnoozed_sentence, why_text,
};
use glintdiff_core::review_queue::view_settings::{
    QueryCheck, SAVE_AS_VIEW, SAVE_FILTER_FIRST, SavedViews, ViewForm,
};
use glintdiff_core::review_queue::{
    AccountStatus, CiRollup, Known, QueueItemKey, QueueView, ReviewQueue, SnoozeUntil, VisibleRow,
};

use crate::activity_view::Spin;
use crate::filter_help::{FilterHelp, TYPING_HINT};
use crate::links::LinkState;
use crate::mouse::{Action, Hit, HitMap};
use crate::queue_detail_view::DetailPane;
use crate::theme::TuiTheme;
use crate::view::{border_track, fill_row, render_scrollbar, wrap_words};

/// What the queue overlay or picker was asked to do.
#[derive(Clone, Debug)]
pub enum QueueMsg {
    MoveDown,
    MoveUp,
    PageDown,
    PageUp,
    Top,
    Bottom,
    /// The view after (`]`) or before (`[`) the selected one.
    NextView,
    PrevView,
    /// A click on a view's tab.
    SelectView(usize),
    /// A click on a row: the cursor goes there; a click on the row under the cursor opens it.
    ClickRow(usize),
    /// `f` or `/`: the filter field takes the keyboard.
    FilterFocus,
    FilterChar(char),
    FilterBackspace,
    /// `Enter` in the filter field: the filter stays and the field lets go of the keyboard.
    FilterDone,
    /// `Esc` in the filter field: the filter is cleared.
    FilterClear,
    /// `?`: every filter there is, in a list under the filter field.
    FilterList,
    /// `Esc` while that list or the completions show: they close, and nothing else.
    FilterListClose,
    /// `↓` / `↑` in the list.
    FilterListStep {
        down: bool,
    },
    /// `Tab` in the filter field: completes what is typed, or puts right what is wrong.
    FilterComplete,
    /// `Enter` on a chosen line of the list, or a click on the line at that index.
    FilterTake(Option<usize>),
    /// `r`: fetch the selected view now, however fresh it is.
    Refresh,
    /// `Enter`: open the row under the cursor, or turn the queue on while it is off.
    Activate,
    /// An event of a run.
    Event {
        seq: u64,
        event: Box<QueueEvent>,
    },
    /// The clone of a row's repository among the known ones, or none. `recent` says whether
    /// the recently opened repositories were among them (`remember_recent_repositories`).
    Found {
        key: QueueItemKey,
        clone: Option<PathBuf>,
        recent: bool,
    },
    /// The question about unsaved text: move between its two answers.
    ConfirmToggle,
    /// The question about unsaved text: `Enter` presses the selected answer.
    ConfirmAnswer,
    /// The question about unsaved text: `Esc` stays.
    ConfirmStay,
    /// `S`: save the selected view with the filter as a view of its own; asks for its name.
    SaveViewStart,
    /// A character of the new view's name.
    SaveViewChar(char),
    SaveViewBackspace,
    /// `Enter` in the name prompt: save the view.
    SaveViewConfirm,
    /// `Esc` in the name prompt: nothing is saved.
    SaveViewCancel,
    /// `E`: edit the views in Settings.
    EditViews,
    /// `z`: ask how long to snooze the row under the cursor.
    Snooze,
    /// The snooze question: move between its two answers.
    SnoozeToggle,
    /// The snooze question: `Enter` snoozes as the selected answer says.
    SnoozeAnswer,
    /// The snooze question: `c` (until it changes) or `t` (until tomorrow).
    SnoozeUntil(SnoozeUntil),
    /// The snooze question: `Esc` snoozes nothing.
    SnoozeCancel,
    /// `u`: bring the snoozed row under the cursor back into its views.
    Unsnooze,
    /// `Tab` while the details show: the keyboard goes from the rows to the details (where
    /// the moving keys scroll them) and back.
    SwitchFocus,
    /// A turn of the wheel over the details: they scroll by that many rows, and the keyboard
    /// stays where it is.
    ScrollDetail(isize),
    /// `p`: hide or show the details.
    ToggleDetail,
    /// The answer of a pull request's details.
    Detail(Box<DetailAnswer>),
    /// `Esc` or `q`: close the overlay, or leave the picker.
    Close,
}

/// What the panel asks its host to do. The panel itself reads and writes nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum QueueEffect {
    /// Start a network run for `request`, dropping one on its way.
    StartRun(QueueRequest),
    /// Start the local join of the rows the queue holds.
    StartLocal(LocalRequest),
    /// Keep the listings in the snapshot file.
    SaveSnapshot,
    /// Keep the snoozes in their file.
    SaveSnoozes,
    /// Look for the clone of the row's repository among the known repositories.
    FindRepository(QueueItemKey),
    /// Open the pull request in `clone`. `confirmed` when the reviewer already answered the
    /// question about unsaved text.
    Open {
        key: QueueItemKey,
        clone: PathBuf,
        confirmed: bool,
    },
    /// Save `[review_queue] enabled = true`.
    TurnOn,
    /// Add the draft of `form` to the views of the settings file, read again first, and
    /// answer with [`QueuePanel::view_saved`].
    SaveView(ViewForm),
    /// Open the views in Settings.
    EditViews,
    /// Read a pull request's details from its host, on a thread of its own, and answer with
    /// [`QueueMsg::Detail`].
    ReadDetail(DetailRequest),
    /// Leave the overlay or the picker; the runs and the reading of details are dropped.
    Close,
}

/// The question asked before a row of another repository is opened over unsaved text.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingOpen {
    pub key: QueueItemKey,
    pub clone: PathBuf,
    /// What would be lost, one line each.
    pub drafts: Vec<&'static str>,
    /// The answer `Enter` presses. It starts on the one that loses nothing.
    pub discard_selected: bool,
}

/// The question asked before a row is snoozed: until it changes, or until tomorrow.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingSnooze {
    pub key: QueueItemKey,
    /// The answer `Enter` presses: until tomorrow when set, until it changes otherwise.
    pub tomorrow_selected: bool,
}

/// The row last opened from the queue, and where: what "Next in Review Queue" goes on from.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenedFrom {
    /// The view it was opened from, by its name.
    pub view: String,
    pub key: QueueItemKey,
    /// The review it was opened as, and the repository it was fetched in.
    pub review: PullRequestKey,
    pub clone: PathBuf,
}

/// The Review Queue as the terminal shows it.
pub struct QueuePanel {
    pub queue: ReviewQueue,
    /// The usable views of `[review_queue]`, each with its parsed query.
    pub views: Vec<(QueueView, ViewQuery)>,
    /// The selected view, an index into `views`.
    pub view: usize,
    /// The ad hoc filter as typed.
    pub filter: String,
    /// What of the filter can be read, which is what the rows go by; the one before while the
    /// last term is still being typed.
    filter_query: Option<ViewQuery>,
    /// Why the filter does not parse, and what would be right.
    pub filter_error: Option<String>,
    /// What can be typed next, and which of it is chosen.
    filter_help: FilterHelp,
    /// The filter field has the keyboard.
    pub filter_editing: bool,
    /// The row under the cursor, an index into the rows of the view.
    pub cursor: usize,
    /// The first row drawn. Set while drawing, so the cursor is always in view.
    scroll: Cell<usize>,
    /// Rows the last frame had room for, for paging.
    page: Cell<usize>,
    /// A sentence about the last row opened: no clone was found, or opening failed.
    pub notice: Option<String>,
    /// The row whose clone is being looked for.
    pub looking_up: Option<QueueItemKey>,
    /// What the picker of `glintdiff queue` is doing with the row it opens (fetching it).
    pub progress: Option<String>,
    /// Which frame of the activity spinner to draw, set by the event loop before each frame.
    pub spin: Spin,
    /// The question about unsaved text, while it waits for an answer.
    pub confirm: Option<PendingOpen>,
    /// The name prompt of Save as view, while it is open: the new view's query is the
    /// selected view's and the filter's together.
    pub save_view: Option<ViewForm>,
    /// What the last save of a view did.
    pub saved_view: Option<String>,
    /// The question how long to snooze, while it waits for an answer.
    pub snooze: Option<PendingSnooze>,
    /// What the last snooze, bring-back or "next" did, in a sentence.
    pub said: Option<String>,
    /// The row whose pull request is being fetched from the queue, before the fetch succeeds:
    /// the view name, pull request key, and clone.
    pub opening: Option<(String, QueueItemKey, PathBuf)>,
    /// The row last opened from the queue.
    pub opened: Option<OpenedFrom>,
    /// The listings changed since they were last saved.
    pub snapshot_dirty: bool,
    /// Where "updated 4m ago" and a row's age are read against.
    pub clock: Clock,
    /// The details read so far, in memory only.
    pub details: DetailCache,
    /// The details of the row under the cursor, as they are drawn.
    pub detail: Option<DetailView>,
    /// The description of `detail`, laid out, and where the details are scrolled to.
    pub detail_pane: DetailPane,
    /// The details have the keyboard: the moving keys scroll them.
    pub detail_focus: bool,
    /// The details are hidden (`p`).
    pub detail_hidden: bool,
    /// The last frame drew the details: only then can `Tab` give them the keyboard.
    detail_drawn: Cell<bool>,
}

impl Default for QueuePanel {
    fn default() -> Self {
        Self::new(ReviewQueue::default(), &AppConfig::default())
    }
}

impl QueuePanel {
    /// A panel over `queue` (a snapshot, or nothing) with the views of `config`.
    pub fn new(queue: ReviewQueue, config: &AppConfig) -> Self {
        let mut panel = Self {
            queue,
            views: Vec::new(),
            view: 0,
            filter: String::new(),
            filter_query: None,
            filter_error: None,
            filter_help: FilterHelp::default(),
            filter_editing: false,
            cursor: 0,
            scroll: Cell::new(0),
            page: Cell::new(10),
            notice: None,
            looking_up: None,
            progress: None,
            spin: Spin::default(),
            confirm: None,
            save_view: None,
            saved_view: None,
            snooze: None,
            said: None,
            opening: None,
            opened: None,
            snapshot_dirty: false,
            clock: Clock::default(),
            details: DetailCache::default(),
            detail: None,
            detail_pane: DetailPane::default(),
            detail_focus: false,
            detail_hidden: false,
            // A panel not drawn yet will draw them, unless they are hidden.
            detail_drawn: Cell::new(true),
        };
        panel.configure(config);
        panel
    }

    /// Takes the views and the issue links of `config`, after it changed: a custom-search
    /// listing of a view that is gone is dropped.
    pub fn configure(&mut self, config: &AppConfig) {
        self.details.use_issue_links(&config.issue_links);
        self.take_views(&config.review_queue);
    }

    fn take_views(&mut self, config: &ReviewQueueConfig) {
        self.views = config.usable_views();
        let queries: Vec<&ViewQuery> = self.views.iter().map(|(_, query)| query).collect();
        // A listing that was dropped must leave the snapshot too.
        self.snapshot_dirty |= self.queue.retain_views(&queries);
        self.view = self.view.min(self.views.len().saturating_sub(1));
        self.clamp_cursor();
    }

    /// The query of the selected view.
    pub fn view_query(&self) -> Option<&ViewQuery> {
        self.views.get(self.view).map(|(_, query)| query)
    }

    /// The rows of the selected view under the filter, in the order core gives them.
    pub fn rows(&self) -> Vec<VisibleRow<'_>> {
        self.view_query()
            .map(|view| self.queue.rows(view, self.filter_query.as_ref()))
            .unwrap_or_default()
    }

    /// The row under the cursor.
    pub fn selected_key(&self) -> Option<QueueItemKey> {
        self.rows()
            .get(self.cursor)
            .map(|row| row.row.item.key.clone())
    }

    fn clamp_cursor(&mut self) {
        let len = self.rows().len();
        self.cursor = self.cursor.min(len.saturating_sub(1));
    }

    /// The panel is shown: the rows it holds get their local facts again (a review may have
    /// been opened meanwhile), and the selected view is fetched when it is stale. Nothing is
    /// asked while the queue is off.
    pub fn shown(&mut self, config: &ReviewQueueConfig) -> Vec<QueueEffect> {
        self.notice = None;
        self.said = None;
        if !config.enabled {
            return Vec::new();
        }
        let mut effects = self.expire_snoozes();
        if let Some(request) = self.queue.local_request() {
            effects.push(QueueEffect::StartLocal(request));
        }
        effects.extend(self.refresh(config, false));
        effects.extend(self.sync_detail());
        effects
    }

    fn refresh(&mut self, config: &ReviewQueueConfig, force: bool) -> Option<QueueEffect> {
        if !config.enabled {
            return None;
        }
        let refresh_after = Duration::from_secs(u64::from(config.refresh_after_minutes) * 60);
        let now = self.clock.now();
        let view = self.views.get(self.view).map(|(_, query)| query)?;
        self.queue
            .refresh_request(view, now, refresh_after, force)
            .map(QueueEffect::StartRun)
    }

    fn select_view(&mut self, view: usize, config: &ReviewQueueConfig) -> Vec<QueueEffect> {
        if view >= self.views.len() || view == self.view {
            return Vec::new();
        }
        self.view = view;
        self.cursor = 0;
        self.follow_filter();
        self.refresh(config, false).into_iter().collect()
    }

    fn set_filter(&mut self, text: String) {
        self.filter = text;
        self.follow_filter();
        // While the last term is typed the rows stay as they are; one that is wrong is left out.
        if !self.filter_help.is_unfinished() {
            self.filter_query = Written::read(&self.filter).query();
        }
        self.filter_error = self.filter_help.sentence(false);
        self.cursor = 0;
    }

    /// Works out what can be typed next: the text, the view or the rows changed.
    fn follow_filter(&mut self) {
        let listed = match self.view_query() {
            Some(view) => Listed::of(self.queue.rows(view, None).into_iter().map(|row| row.row)),
            None => Listed::default(),
        };
        self.filter_help.follow(&self.filter, &listed);
    }

    /// Ends the snoozes that are over now; when any did, the snoozes are saved.
    fn expire_snoozes(&mut self) -> Vec<QueueEffect> {
        if self.queue.expire_snoozes(self.clock.now()) {
            self.clamp_cursor();
            vec![QueueEffect::SaveSnoozes]
        } else {
            Vec::new()
        }
    }

    /// "Next in Review Queue": the row after the one last opened from the queue, in the view
    /// it was opened from (the selected view when none was), with rows known to have no clone
    /// skipped. `Ok` puts the cursor on it and asks for its clone, as `Enter` does, with the
    /// sentence for the status line; `Err` is the sentence that says why nothing opens. Never
    /// asks a host.
    pub fn next_in_queue(
        &mut self,
        config: &ReviewQueueConfig,
    ) -> Result<(Vec<QueueEffect>, String), String> {
        if !config.enabled {
            return Err(
                "The Review Queue is off: Q shows it, and Enter there turns it on.".to_string(),
            );
        }
        if self.looking_up.is_some() {
            return Err("A pull request of the Review Queue is being opened.".to_string());
        }
        let mut effects = self.expire_snoozes();
        if let Some(opened) = &self.opened {
            let Some(index) = self.resolve_opened_view() else {
                return Err(format!(
                    "The view {} is no longer in the Review Queue.",
                    one_line(&opened.view)
                ));
            };
            if index != self.view {
                self.view = index;
                self.cursor = 0;
            }
        }
        let Some((view, query)) = self.views.get(self.view) else {
            return Err("The Review Queue has no view to go on in.".to_string());
        };
        let after = self.opened.as_ref().map(|opened| &opened.key);
        let Some(next) = self
            .queue
            .next_after(query, self.filter_query.as_ref(), after)
            .map(|row| row.item.key.clone())
        else {
            return Err(nothing_next_sentence(&view.name, after));
        };
        let sentence = next_sentence(&view.name, &next);
        if let Some(at) = self.rows().iter().position(|row| row.row.item.key == next) {
            self.cursor = at;
        }
        self.notice = None;
        self.said = None;
        self.looking_up = Some(next.clone());
        // The details follow the cursor to the row that is looked up.
        effects.extend(self.sync_detail());
        effects.push(QueueEffect::FindRepository(next));
        Ok((effects, sentence))
    }

    /// Notes that `key` is being fetched from the selected view in `clone`; [`Self::finish_open`]
    /// commits it to [`Self::opened`] once the fetch succeeds.
    pub fn begin_open(&mut self, key: QueueItemKey, clone: PathBuf) {
        let view = self
            .views
            .get(self.view)
            .map(|(view, _)| view.name.clone())
            .unwrap_or_default();
        self.opening = Some((view, key, clone));
    }

    /// Commits a pending open once the pull request fetch succeeds.
    pub fn finish_open(&mut self, review: &PullRequestKey) {
        let Some((view, key, clone)) = self.opening.take() else {
            return;
        };
        if key.number == review.number() {
            self.opened = Some(OpenedFrom {
                view,
                key,
                review: review.clone(),
                clone,
            });
        }
    }

    /// Clears a pending open that was cancelled, failed, or edited into another pull request.
    pub fn cancel_open(&mut self) {
        self.opening = None;
    }

    /// Remembers that `key` was opened from the selected view as `review`, in `clone`.
    pub fn opened(&mut self, key: QueueItemKey, review: PullRequestKey, clone: PathBuf) {
        let view = self
            .views
            .get(self.view)
            .map(|(view, _)| view.name.clone())
            .unwrap_or_default();
        self.opened = Some(OpenedFrom {
            view,
            key,
            review,
            clone,
        });
    }

    /// The current tab index of the view the last row was opened from, if it is still configured.
    fn resolve_opened_view(&self) -> Option<usize> {
        let opened = self.opened.as_ref()?;
        self.views
            .iter()
            .position(|(view, _)| view.name.trim() == opened.view.trim())
    }

    /// The name of the view the last row was opened from, while it is among the views.
    pub fn opened_view_name(&self) -> Option<&str> {
        let index = self.resolve_opened_view()?;
        self.views.get(index).map(|(view, _)| view.name.as_str())
    }

    /// Whether the selected view or the active ad-hoc filter asks for snoozed rows.
    fn shows_snoozed(&self) -> bool {
        self.view_query().is_some_and(ViewQuery::shows_snoozed)
            || self
                .filter_query
                .as_ref()
                .is_some_and(ViewQuery::shows_snoozed)
    }

    /// Answers `msg`. `config` is the `[review_queue]` in use.
    pub fn handle(&mut self, msg: QueueMsg, config: &ReviewQueueConfig) -> Vec<QueueEffect> {
        let mut effects = self.expire_snoozes();
        // Details a terminal no longer draws gave the keyboard back for good.
        if !self.detail_shown() {
            self.detail_focus = false;
        }
        effects.extend(self.answer(msg, config));
        // A panel that is left asks for nothing more. Opening a row can leave it or ask a
        // question over it; the host drops what is asked once the queue is gone.
        let leaves = effects
            .iter()
            .any(|effect| matches!(effect, QueueEffect::Close | QueueEffect::EditViews));
        if config.enabled && !leaves {
            effects.extend(self.sync_detail());
        }
        effects
    }

    /// Whether the details are drawn, so `Tab` can give them the keyboard.
    pub fn detail_shown(&self) -> bool {
        self.detail_drawn.get() && !self.detail_hidden && self.detail.is_some()
    }

    /// Whether the details have the keyboard: given it with `Tab`, and still drawn. Details a
    /// smaller terminal no longer draws give it back to the rows, for good at the next
    /// message.
    pub fn details_focused(&self) -> bool {
        self.detail_focus && self.detail_shown()
    }

    /// Builds the details of the row under the cursor again from what is known, and asks for
    /// them when the cache wants them and they are not hidden. Cheap: one row, no request
    /// unless the cache says so. A terminal too small to draw them still asks, since a frame
    /// cannot ask and the next one may have the room.
    fn sync_detail(&mut self) -> Vec<QueueEffect> {
        let now = self.clock.now();
        let selected = self.rows().get(self.cursor).map(|row| row.row.clone());
        let Some(row) = selected else {
            self.detail = None;
            self.detail_focus = false;
            return Vec::new();
        };
        let mut effects = Vec::new();
        if !self.detail_hidden && self.details.wants(&row, now) {
            effects.push(QueueEffect::ReadDetail(self.details.request(&row)));
        }
        let viewer = self
            .view_query()
            .map(|view| self.queue.accounts(view))
            .unwrap_or_default()
            .into_iter()
            .find(|account| account.host.eq_ignore_ascii_case(&row.item.key.host))
            .and_then(|account| account.login)
            .unwrap_or_default();
        let view = DetailView::build(&row, &mut self.details, &viewer, now);
        if self.detail.as_ref().map(|detail| &detail.key) != Some(&view.key) {
            self.detail_pane.to_top();
        }
        self.detail_pane.set_description(&view.description);
        self.detail = Some(view);
        effects
    }

    /// The details on their way, as an activity of the app: the selected row's when they are,
    /// else the first of the others.
    pub fn detail_activity(&self) -> Option<glintdiff_core::activity::Activity> {
        let selected = self
            .selected_key()
            .filter(|key| self.details.get(key).is_some_and(|entry| entry.loading));
        let key = selected.or_else(|| {
            self.details
                .loading()
                .min_by(|a, b| (&a.repo_path, a.number).cmp(&(&b.repo_path, b.number)))
                .cloned()
        })?;
        Some(glintdiff_core::activity::Activity::reading_details(
            &format!("{}#{}", key.repo_path, key.number),
        ))
    }

    fn answer(&mut self, msg: QueueMsg, config: &ReviewQueueConfig) -> Vec<QueueEffect> {
        // Details arrive under any question, like a run's events.
        let msg = match msg {
            QueueMsg::Detail(answer) => {
                self.details.apply(*answer, self.clock.now());
                return Vec::new();
            }
            msg => msg,
        };
        if let Some(pending) = &mut self.snooze {
            return match msg {
                QueueMsg::SnoozeToggle => {
                    pending.tomorrow_selected = !pending.tomorrow_selected;
                    Vec::new()
                }
                QueueMsg::SnoozeAnswer => {
                    let until = if pending.tomorrow_selected {
                        SnoozeUntil::Tomorrow
                    } else {
                        SnoozeUntil::Changed
                    };
                    self.snooze_selected(until)
                }
                QueueMsg::SnoozeUntil(until) => self.snooze_selected(until),
                QueueMsg::SnoozeCancel | QueueMsg::Close => {
                    self.snooze = None;
                    Vec::new()
                }
                QueueMsg::Event { seq, event } => self.apply(seq, *event),
                QueueMsg::Found { key, clone, recent } => self.found(key, clone, recent),
                _ => Vec::new(),
            };
        }
        if let Some(pending) = &mut self.confirm {
            return match msg {
                QueueMsg::ConfirmToggle => {
                    pending.discard_selected = !pending.discard_selected;
                    Vec::new()
                }
                QueueMsg::ConfirmAnswer => {
                    let pending = self.confirm.take().expect("a question is asked");
                    if pending.discard_selected {
                        vec![QueueEffect::Open {
                            key: pending.key,
                            clone: pending.clone,
                            confirmed: true,
                        }]
                    } else {
                        Vec::new()
                    }
                }
                QueueMsg::ConfirmStay | QueueMsg::Close => {
                    self.confirm = None;
                    Vec::new()
                }
                // Runs go on under the question; nothing else reaches the rows.
                QueueMsg::Event { seq, event } => self.apply(seq, *event),
                QueueMsg::Found { key, clone, recent } => self.found(key, clone, recent),
                _ => Vec::new(),
            };
        }
        if let Some(form) = &mut self.save_view {
            match msg {
                QueueMsg::SaveViewChar(ch) => {
                    form.draft.name.push(ch);
                    form.notice = None;
                }
                QueueMsg::SaveViewBackspace => {
                    form.draft.name.pop();
                    form.notice = None;
                }
                QueueMsg::SaveViewConfirm => return vec![QueueEffect::SaveView(form.clone())],
                QueueMsg::SaveViewCancel | QueueMsg::Close => self.save_view = None,
                QueueMsg::Event { seq, event } => return self.apply(seq, *event),
                QueueMsg::Found { key, clone, recent } => return self.found(key, clone, recent),
                _ => {}
            }
            return Vec::new();
        }
        match msg {
            QueueMsg::MoveDown if self.details_focused() => self.detail_pane.scroll_by(1),
            QueueMsg::MoveUp if self.details_focused() => self.detail_pane.scroll_by(-1),
            QueueMsg::PageDown if self.details_focused() => {
                self.detail_pane.scroll_by(self.detail_pane.page() as isize);
            }
            QueueMsg::PageUp if self.details_focused() => {
                self.detail_pane
                    .scroll_by(-(self.detail_pane.page() as isize));
            }
            QueueMsg::Top if self.details_focused() => self.detail_pane.to_top(),
            QueueMsg::Bottom if self.details_focused() => self.detail_pane.to_bottom(),
            QueueMsg::MoveDown => self.step(1),
            QueueMsg::MoveUp => self.step(-1),
            QueueMsg::PageDown => self.step(self.page.get().max(1) as isize),
            QueueMsg::PageUp => self.step(-(self.page.get().max(1) as isize)),
            QueueMsg::Top => self.cursor = 0,
            QueueMsg::Bottom => self.cursor = self.rows().len().saturating_sub(1),
            QueueMsg::NextView if !self.views.is_empty() => {
                return self.select_view((self.view + 1) % self.views.len(), config);
            }
            QueueMsg::PrevView if !self.views.is_empty() => {
                let view = (self.view + self.views.len() - 1) % self.views.len();
                return self.select_view(view, config);
            }
            QueueMsg::NextView | QueueMsg::PrevView => {}
            QueueMsg::SelectView(view) => return self.select_view(view, config),
            QueueMsg::ClickRow(row) => {
                self.detail_focus = false;
                if row == self.cursor && !self.filter_editing {
                    return self.handle(QueueMsg::Activate, config);
                }
                self.cursor = row.min(self.rows().len().saturating_sub(1));
            }
            QueueMsg::FilterFocus => {
                self.filter_editing = true;
                self.detail_focus = false;
                self.follow_filter();
            }
            QueueMsg::FilterList => {
                self.filter_editing = true;
                self.detail_focus = false;
                // After what is typed already, where the next filter can start.
                if self.filter.ends_with(|ch: char| !ch.is_whitespace()) {
                    let text = format!("{} ", self.filter);
                    self.set_filter(text);
                } else {
                    self.follow_filter();
                }
                self.filter_help.ask();
            }
            QueueMsg::FilterListClose => self.filter_help.close(),
            QueueMsg::FilterListStep { down } => self.filter_help.step(down),
            QueueMsg::FilterComplete => {
                if let Some(text) = self.filter_help.complete() {
                    self.set_filter(text);
                }
            }
            QueueMsg::FilterTake(at) => {
                if let Some(text) = self.filter_help.take(at) {
                    self.set_filter(text);
                }
            }
            QueueMsg::FilterChar(ch) => {
                let mut text = std::mem::take(&mut self.filter);
                text.push(ch);
                self.set_filter(text);
            }
            QueueMsg::FilterBackspace => {
                let mut text = std::mem::take(&mut self.filter);
                text.pop();
                self.set_filter(text);
            }
            QueueMsg::FilterDone => {
                self.filter_editing = false;
                // Nothing is being typed any more: the rows are those of what the line says.
                self.filter_query = Written::read(&self.filter).query();
                self.clamp_cursor();
            }
            QueueMsg::FilterClear => {
                self.filter_editing = false;
                self.set_filter(String::new());
            }
            QueueMsg::Refresh => {
                if self
                    .view_query()
                    .is_some_and(|view| matches!(view.source(), Ok(Source::Held)))
                {
                    self.said = Some(HELD_VIEW_REFRESH_NOTE.to_string());
                    return Vec::new();
                }
                return self.refresh(config, true).into_iter().collect();
            }
            QueueMsg::Activate if !config.enabled => return vec![QueueEffect::TurnOn],
            QueueMsg::Activate => {
                if self.looking_up.is_some() {
                    return Vec::new();
                }
                let Some(key) = self.selected_key() else {
                    return Vec::new();
                };
                self.notice = None;
                self.looking_up = Some(key.clone());
                return vec![QueueEffect::FindRepository(key)];
            }
            QueueMsg::Event { seq, event } => return self.apply(seq, *event),
            QueueMsg::Found { key, clone, recent } => return self.found(key, clone, recent),
            QueueMsg::SaveViewStart => self.begin_save_view(),
            QueueMsg::SaveViewChar(_)
            | QueueMsg::SaveViewBackspace
            | QueueMsg::SaveViewConfirm
            | QueueMsg::SaveViewCancel => {}
            QueueMsg::EditViews => return vec![QueueEffect::EditViews],
            QueueMsg::Snooze => {
                if let Some(key) = self.selected_key() {
                    self.notice = None;
                    self.said = None;
                    self.snooze = Some(PendingSnooze {
                        key,
                        tomorrow_selected: false,
                    });
                }
            }
            QueueMsg::Unsnooze => {
                let Some(key) = self.selected_key() else {
                    return Vec::new();
                };
                self.notice = None;
                if self.queue.unsnooze(&key) {
                    self.said = Some(unsnoozed_sentence(&key));
                    self.clamp_cursor();
                    return vec![QueueEffect::SaveSnoozes];
                }
                self.said = Some(format!(
                    "{} is not snoozed: z snoozes it.",
                    one_line(&key.label())
                ));
            }
            QueueMsg::SwitchFocus => {
                self.detail_focus = !self.details_focused() && self.detail_shown();
            }
            QueueMsg::ScrollDetail(rows) => self.detail_pane.scroll_by(rows),
            QueueMsg::ToggleDetail => {
                self.detail_hidden = !self.detail_hidden;
                self.detail_focus = false;
            }
            QueueMsg::ConfirmToggle
            | QueueMsg::ConfirmAnswer
            | QueueMsg::ConfirmStay
            | QueueMsg::SnoozeToggle
            | QueueMsg::SnoozeAnswer
            | QueueMsg::SnoozeUntil(_)
            | QueueMsg::SnoozeCancel
            | QueueMsg::Detail(_) => {}
            QueueMsg::Close => {
                self.looking_up = None;
                return vec![QueueEffect::Close];
            }
        }
        Vec::new()
    }

    /// Opens the name prompt of Save as view, or says why there is nothing to save: no
    /// filter, or one that cannot be read.
    fn begin_save_view(&mut self) {
        self.saved_view = None;
        let Some((view, _)) = self.views.get(self.view) else {
            return;
        };
        if self.filter.trim().is_empty() || self.filter_error.is_some() {
            self.notice = Some(SAVE_FILTER_FIRST.to_string());
            return;
        }
        let mut form = ViewForm::default();
        form.begin_save_filter(&view.query, &self.filter);
        self.notice = None;
        self.save_view = Some(form);
    }

    /// The answer to [`QueueEffect::SaveView`]. `config` holds the views as saved. Saved, the
    /// new view is selected and the filter, which it now holds, is cleared; refused or not
    /// written, the prompt stays with the reason.
    pub fn view_saved(
        &mut self,
        mut form: ViewForm,
        outcome: Result<Option<SavedViews>, String>,
        config: &ReviewQueueConfig,
    ) -> Vec<QueueEffect> {
        match outcome {
            Ok(Some(saved)) => {
                self.save_view = None;
                // The prompt holds the keyboard, so the view it was opened on is still chosen.
                let from = self.view_query().cloned();
                let next_views = config.usable_views();
                // Save as view adds the view at the end of the list.
                let name = saved.views.last().map(|view| view.name.trim().to_string());
                let at = name.and_then(|name| {
                    next_views
                        .iter()
                        .rposition(|(view, _)| view.name.trim() == name)
                });
                // Copy before `configure` (`retain_views`), so an externally removed `from`
                // view is not dropped before its listing is copied.
                if let (Some(from), Some((_, to))) = (&from, at.and_then(|at| next_views.get(at))) {
                    self.snapshot_dirty |= self.queue.copy_search_listing(from, to);
                }
                self.take_views(config);
                self.set_filter(String::new());
                self.filter_editing = false;
                self.saved_view = Some(saved.message.clone());
                let mut effects = match at {
                    Some(at) if at != self.view => self.select_view(at, config),
                    _ => Vec::new(),
                };
                if std::mem::take(&mut self.snapshot_dirty) {
                    effects.push(QueueEffect::SaveSnapshot);
                }
                effects
            }
            Ok(None) => {
                self.save_view = Some(form);
                Vec::new()
            }
            Err(sentence) => {
                form.fail(sentence);
                self.save_view = Some(form);
                Vec::new()
            }
        }
    }

    /// Snoozes the row the question is about, and keeps the snoozes.
    fn snooze_selected(&mut self, until: SnoozeUntil) -> Vec<QueueEffect> {
        let Some(pending) = self.snooze.take() else {
            return Vec::new();
        };
        if !self.queue.snooze(&pending.key, until, &self.clock) {
            return Vec::new();
        }
        self.said = Some(snoozed_sentence(&pending.key, until));
        self.clamp_cursor();
        vec![QueueEffect::SaveSnoozes]
    }

    fn step(&mut self, delta: isize) {
        let len = self.rows().len();
        if len == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = self.cursor.saturating_add_signed(delta).min(len - 1);
    }

    fn apply(&mut self, seq: u64, event: QueueEvent) -> Vec<QueueEffect> {
        let finished = event == QueueEvent::Finished;
        let key = self.selected_key();
        let changed = self.queue.apply(seq, event, self.clock.now());
        // The cursor stays on its row when rows arrive above it.
        if let Some(key) = key
            && let Some(at) = self.rows().iter().position(|row| row.row.item.key == key)
        {
            self.cursor = at;
        }
        self.clamp_cursor();
        if self.filter_editing {
            self.follow_filter();
        }
        self.snapshot_dirty |= changed;
        // Only a network run's end changes what the snapshot keeps.
        if finished && changed {
            self.snapshot_dirty = false;
            return vec![QueueEffect::SaveSnapshot];
        }
        Vec::new()
    }

    fn found(
        &mut self,
        key: QueueItemKey,
        clone: Option<PathBuf>,
        recent: bool,
    ) -> Vec<QueueEffect> {
        if self.looking_up.as_ref() != Some(&key) {
            return Vec::new();
        }
        self.looking_up = None;
        match clone {
            Some(clone) => vec![QueueEffect::Open {
                key,
                clone,
                confirmed: false,
            }],
            None => {
                // Its rows say so from now on, and "next" steps over them.
                self.queue.note_no_clone(&key);
                self.notice = Some(no_clone_sentence(&key, recent));
                Vec::new()
            }
        }
    }

    /// Asks before opening `key` in `clone`, which would lose `drafts`.
    pub fn ask_before_open(
        &mut self,
        key: QueueItemKey,
        clone: PathBuf,
        drafts: Vec<&'static str>,
    ) {
        self.confirm = Some(PendingOpen {
            key,
            clone,
            drafts,
            discard_selected: false,
        });
    }
}

/// What the queue says when a row's repository has no clone among the known ones. `recent`
/// says whether the recently opened repositories were looked in: while they are not
/// remembered, the sentence names the setting that remembers them.
pub fn no_clone_sentence(key: &QueueItemKey, recent: bool) -> String {
    let repo = one_line(&key.repo_path);
    let label = one_line(&key.label());
    if recent {
        format!(
            "{repo} has no clone among the repositories GlintDiff has opened: open GlintDiff in \
             its folder, then open {label} from the queue."
        )
    } else {
        format!(
            "{repo} has no clone GlintDiff knows of: it remembers the repositories it opens only \
             while remember_recent_repositories is on. Turn it on in Settings, or open GlintDiff \
             in the clone's folder, then open {label} from the queue."
        )
    }
}

/// The panel's keys. `None` for a key that means nothing here. While the queue is off
/// (`enabled` false) only `Enter` (turn it on), `Esc` and `q` mean anything.
pub fn map_key(key: KeyEvent, panel: &QueuePanel, enabled: bool) -> Option<QueueMsg> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    if !enabled {
        return match key.code {
            KeyCode::Enter if !ctrl => Some(QueueMsg::Activate),
            KeyCode::Esc | KeyCode::Char('q') if !ctrl => Some(QueueMsg::Close),
            _ => None,
        };
    }
    if panel.snooze.is_some() {
        return match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Some(QueueMsg::SnoozeCancel),
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                Some(QueueMsg::SnoozeToggle)
            }
            KeyCode::Enter => Some(QueueMsg::SnoozeAnswer),
            KeyCode::Char('c') => Some(QueueMsg::SnoozeUntil(SnoozeUntil::Changed)),
            KeyCode::Char('t') => Some(QueueMsg::SnoozeUntil(SnoozeUntil::Tomorrow)),
            _ => None,
        };
    }
    if panel.confirm.is_some() {
        return match key.code {
            KeyCode::Esc | KeyCode::Char('n') => Some(QueueMsg::ConfirmStay),
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                Some(QueueMsg::ConfirmToggle)
            }
            KeyCode::Enter => Some(QueueMsg::ConfirmAnswer),
            _ => None,
        };
    }
    // The list under the filter field takes the keys that move, and Esc closes it alone.
    if panel.filter_editing && panel.filter_help.is_open() {
        let down = match key.code {
            KeyCode::Down => Some(true),
            KeyCode::Up => Some(false),
            KeyCode::Char('n') if ctrl => Some(true),
            KeyCode::Char('p') if ctrl => Some(false),
            _ => None,
        };
        if let Some(down) = down {
            return Some(QueueMsg::FilterListStep { down });
        }
        match key.code {
            KeyCode::Esc => return Some(QueueMsg::FilterListClose),
            KeyCode::Enter if panel.filter_help.has_chosen() => {
                return Some(QueueMsg::FilterTake(None));
            }
            _ => {}
        }
    }
    if ctrl {
        return match key.code {
            KeyCode::Char('d') => Some(QueueMsg::PageDown),
            KeyCode::Char('u') => Some(QueueMsg::PageUp),
            KeyCode::Char('n') => Some(QueueMsg::MoveDown),
            KeyCode::Char('p') => Some(QueueMsg::MoveUp),
            _ => None,
        };
    }
    if panel.save_view.is_some() {
        return match key.code {
            KeyCode::Esc => Some(QueueMsg::SaveViewCancel),
            KeyCode::Enter => Some(QueueMsg::SaveViewConfirm),
            KeyCode::Backspace => Some(QueueMsg::SaveViewBackspace),
            KeyCode::Char(ch) => Some(QueueMsg::SaveViewChar(ch)),
            _ => None,
        };
    }
    if panel.filter_editing {
        return match key.code {
            KeyCode::Esc => Some(QueueMsg::FilterClear),
            KeyCode::Enter => Some(QueueMsg::FilterDone),
            KeyCode::Backspace => Some(QueueMsg::FilterBackspace),
            KeyCode::Down => Some(QueueMsg::MoveDown),
            KeyCode::Up => Some(QueueMsg::MoveUp),
            KeyCode::Tab => Some(QueueMsg::FilterComplete),
            KeyCode::Char('?') if panel.filter_help.asks_here() => Some(QueueMsg::FilterList),
            KeyCode::Char(ch) => Some(QueueMsg::FilterChar(ch)),
            _ => None,
        };
    }
    match key.code {
        // The details give the keyboard back to the rows first.
        KeyCode::Esc if panel.details_focused() => Some(QueueMsg::SwitchFocus),
        KeyCode::Tab | KeyCode::BackTab if panel.detail_shown() => Some(QueueMsg::SwitchFocus),
        KeyCode::Char('p') => Some(QueueMsg::ToggleDetail),
        KeyCode::Esc | KeyCode::Char('q') => Some(QueueMsg::Close),
        KeyCode::Down | KeyCode::Char('j') => Some(QueueMsg::MoveDown),
        KeyCode::Up | KeyCode::Char('k') => Some(QueueMsg::MoveUp),
        KeyCode::PageDown => Some(QueueMsg::PageDown),
        KeyCode::PageUp => Some(QueueMsg::PageUp),
        KeyCode::Home | KeyCode::Char('g') => Some(QueueMsg::Top),
        KeyCode::End | KeyCode::Char('G') => Some(QueueMsg::Bottom),
        KeyCode::Char(']') | KeyCode::Tab => Some(QueueMsg::NextView),
        KeyCode::Char('[') | KeyCode::BackTab => Some(QueueMsg::PrevView),
        KeyCode::Char('f') | KeyCode::Char('/') => Some(QueueMsg::FilterFocus),
        KeyCode::Char('?') => Some(QueueMsg::FilterList),
        KeyCode::Char('r') => Some(QueueMsg::Refresh),
        KeyCode::Char('S') => Some(QueueMsg::SaveViewStart),
        KeyCode::Char('E') => Some(QueueMsg::EditViews),
        KeyCode::Char('z') => Some(QueueMsg::Snooze),
        KeyCode::Char('u') => Some(QueueMsg::Unsnooze),
        KeyCode::Enter => Some(QueueMsg::Activate),
        _ => None,
    }
}

/// Rows a turn of the wheel moves.
const WHEEL_ROWS: isize = 3;

/// What a turn of the wheel over the cells `hits` does in the panel: the details under the
/// pointer scroll, anywhere else the cursor moves through the rows.
pub fn wheel(hits: &[Hit], down: bool) -> Vec<QueueMsg> {
    if hits.contains(&Hit::QueueDetail) {
        return vec![QueueMsg::ScrollDetail(if down {
            WHEEL_ROWS
        } else {
            -WHEEL_ROWS
        })];
    }
    if hits.contains(&Hit::FilterList) {
        return vec![QueueMsg::FilterListStep { down }];
    }
    let step = if down {
        QueueMsg::MoveDown
    } else {
        QueueMsg::MoveUp
    };
    vec![step; WHEEL_ROWS as usize]
}

/// What a click on the cells `hits` does in the panel.
pub fn click(hits: &[Hit]) -> Option<QueueMsg> {
    match hits.iter().rev().find(|hit| !matches!(hit, Hit::Dialog))? {
        Hit::DialogItem(row) => Some(QueueMsg::ClickRow(*row)),
        Hit::QueueView(view) => Some(QueueMsg::SelectView(*view)),
        Hit::QueueFilter => Some(QueueMsg::FilterFocus),
        Hit::FilterSuggestion(at) => Some(QueueMsg::FilterTake(Some(*at))),
        Hit::Action(Action::Cancel) => Some(QueueMsg::Close),
        Hit::Action(Action::Confirm) => Some(QueueMsg::Activate),
        Hit::Action(Action::QueueRefresh) => Some(QueueMsg::Refresh),
        _ => None,
    }
}

/// How the panel is drawn: as an overlay over a review, or as the whole screen of the picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueFrame {
    Overlay,
    Picker,
}

/// From this width of the panel on, the details are beside the rows; narrower, below them.
pub const SIDE_BY_SIDE_WIDTH: u16 = 110;
/// The least height of the rows' area that has room for the details below the rows.
const STACKED_MIN_HEIGHT: u16 = 12;

/// Where the rows and the details go in `area`, and the line between them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DetailLayout {
    /// No details: hidden, none selected, or no room.
    None,
    /// The details right of the rows, past a vertical line.
    Beside { divider: Rect, detail: Rect },
    /// The details below the rows, past a horizontal line.
    Below { divider: Rect, detail: Rect },
}

fn detail_layout(panel: &QueuePanel, area: Rect) -> (Rect, DetailLayout) {
    if panel.detail_hidden || panel.detail.is_none() {
        return (area, DetailLayout::None);
    }
    if area.width >= SIDE_BY_SIDE_WIDTH {
        let list_width = u16::try_from(u32::from(area.width) * 11 / 20).unwrap_or(area.width);
        let list = Rect {
            width: list_width,
            ..area
        };
        let divider = Rect {
            x: area.x + list_width,
            width: 1,
            ..area
        };
        let detail = Rect {
            x: divider.x + 1,
            width: area.width - list_width - 1,
            ..area
        };
        return (list, DetailLayout::Beside { divider, detail });
    }
    if area.height >= STACKED_MIN_HEIGHT {
        let detail_height = area.height / 2;
        let list_height = area.height - detail_height - 1;
        let list = Rect {
            height: list_height,
            ..area
        };
        let divider = Rect {
            y: area.y + list_height,
            height: 1,
            ..area
        };
        let detail = Rect {
            y: divider.y + 1,
            height: detail_height,
            ..area
        };
        return (list, DetailLayout::Below { divider, detail });
    }
    (area, DetailLayout::None)
}

/// Draws `panel` in `area`: the view tabs with their counts, the filter, the account's error
/// above the rows, the rows in view, the selected pull request's details beside or below them,
/// and the status line with the account's login. Only the rows that fit are built. `links` is
/// where the terminal's links are kept while it shows them.
#[allow(clippy::too_many_arguments)]
pub fn render(
    panel: &QueuePanel,
    config: &ReviewQueueConfig,
    t: &TuiTheme,
    hits: &HitMap,
    links: Option<&LinkState>,
    frame: &mut Frame<'_>,
    area: Rect,
    kind: QueueFrame,
) {
    frame.render_widget(Clear, area);
    hits.add(area, Hit::Dialog);
    let border = Style::default().fg(t.border_focus);
    let title = match kind {
        QueueFrame::Overlay => " Review Queue ",
        QueueFrame::Picker => " GlintDiff — Review Queue ",
    };
    let mut block = Block::default()
        .title(Span::styled(
            title,
            Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .style(t.surface_style())
        .border_style(border);
    let view = panel.view_query();
    if config.enabled
        && let Some(view) = view
    {
        block = block.title_top(
            Line::from(Span::styled(
                format!(" {} ", status_text(panel, view)),
                Style::default().fg(t.muted),
            ))
            .right_aligned(),
        );
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width < 4 || inner.height < 3 {
        return;
    }

    let footer_y = inner.bottom() - 1;
    let body = Rect {
        height: inner.height - 1,
        ..inner
    };
    if !config.enabled {
        render_off(t, panel.notice.as_deref(), frame, body, kind);
        render_footer(t, hits, frame, inner, footer_y, &off_keys(kind));
        return;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(view_tabs(panel, t, hits, inner));
    lines.push(filter_line(panel, t, hits, inner));
    if let Some(sentence) = panel.filter_help.sentence(panel.filter_editing) {
        for chunk in wrap_words(&sentence, usize::from(inner.width).saturating_sub(12)) {
            lines.push(Line::styled(
                format!("{FILTER_INDENT}{chunk}"),
                Style::default().fg(t.crit),
            ));
        }
    }
    // Under the filter line, or under what is wrong with it.
    let below_filter = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    lines.push(Line::styled(
        "─".repeat(usize::from(inner.width)),
        Style::default().fg(t.border),
    ));
    let accounts = view
        .map(|view| panel.queue.accounts(view))
        .unwrap_or_default();
    for account in accounts.iter().filter(|a| a.error.is_some()) {
        let error = account.error.as_ref().expect("filtered on an error");
        for (i, chunk) in wrap_words(
            &error.to_string(),
            usize::from(inner.width).saturating_sub(4),
        )
        .into_iter()
        .enumerate()
        {
            let prefix = if i == 0 { " ✗ " } else { "   " };
            lines.push(Line::from(vec![
                Span::styled(prefix, Style::default().fg(t.crit)),
                Span::styled(chunk, Style::default().fg(t.warn)),
            ]));
        }
    }
    let notice = (panel.confirm.is_none() && panel.snooze.is_none())
        .then_some(panel.notice.as_deref())
        .flatten();
    let looking = panel.progress.clone().or_else(|| {
        panel
            .looking_up
            .as_ref()
            .map(|key| format!("Looking for a clone of {}…", one_line(&key.repo_path)))
    });
    // The run on its way, counted while it enriches rows.
    if let Some(activity) = panel.queue.activity() {
        lines.push(Line::from(crate::activity_view::spans(
            &activity, 0, panel.spin, t,
        )));
    }
    let said = panel.said.as_deref().filter(|_| panel.snooze.is_none());
    let spinner = format!(" {} ", panel.spin.glyph());
    for (text, color, mark) in [
        (looking.as_deref(), t.info, spinner.as_str()),
        (said, t.info, " ! "),
        (notice, t.warn, " ! "),
        (panel.saved_view.as_deref(), t.good, " ✓ "),
    ] {
        let Some(text) = text else { continue };
        for (i, chunk) in wrap_words(text, usize::from(inner.width).saturating_sub(4))
            .into_iter()
            .enumerate()
        {
            let prefix = if i == 0 { mark } else { "   " };
            lines.push(Line::from(vec![
                Span::styled(prefix.to_string(), Style::default().fg(color)),
                Span::styled(chunk, Style::default().fg(color)),
            ]));
        }
    }

    let header = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .min(body.height);
    frame.render_widget(
        Paragraph::new(lines),
        Rect {
            height: header,
            ..body
        },
    );
    let below_header = Rect {
        y: body.y + header,
        height: body.height - header,
        ..body
    };
    let rows = panel.rows();
    let (list, layout) = if rows.is_empty() {
        (below_header, DetailLayout::None)
    } else {
        detail_layout(panel, below_header)
    };
    panel.detail_drawn.set(layout != DetailLayout::None);
    let divider_style = Style::default().fg(if panel.details_focused() {
        t.border_focus
    } else {
        t.border
    });
    let mut list_track = border_track(area, list);
    match layout {
        DetailLayout::None => {}
        DetailLayout::Beside { divider, detail } => {
            frame.render_widget(
                Paragraph::new(vec![
                    Line::styled("│", divider_style);
                    usize::from(divider.height)
                ]),
                divider,
            );
            list_track = divider;
            hits.add(detail, Hit::QueueDetail);
            render_detail(panel, t, links, frame, detail, area);
        }
        DetailLayout::Below { divider, detail } => {
            frame.render_widget(
                Paragraph::new(Line::styled(
                    "─".repeat(usize::from(divider.width)),
                    divider_style,
                )),
                divider,
            );
            hits.add(detail, Hit::QueueDetail);
            render_detail(panel, t, links, frame, detail, area);
        }
    }
    if rows.is_empty() {
        let count = view.and_then(|view| panel.queue.count(view, None));
        let snoozed = panel.shows_snoozed();
        let text = empty_text(count, panel.filter_query.is_some(), snoozed);
        frame.render_widget(
            Paragraph::new(Line::styled(
                format!("   {text}"),
                Style::default().fg(t.muted),
            )),
            list,
        );
    } else {
        render_rows(panel, &rows, &accounts, t, hits, frame, list, list_track);
    }
    let selected = rows.get(panel.cursor).map(|row| &row.row.item.key);
    render_footer(
        t,
        hits,
        frame,
        inner,
        footer_y,
        &row_keys(panel, selected, kind, usize::from(inner.width)),
    );
    if panel.filter_editing && below_filter < body.height {
        let indent = u16::try_from(FILTER_INDENT.len()).unwrap_or_default();
        let room = Rect {
            x: body.x + indent.min(body.width),
            y: body.y + below_filter,
            width: body.width.saturating_sub(indent + 1),
            height: body.height - below_filter,
        };
        panel.filter_help.render(t, Some(hits), frame, room, false);
    }
    if let Some(pending) = &panel.confirm {
        render_confirm(pending, t, frame, area);
    }
    if let Some(pending) = &panel.snooze {
        render_snooze(pending, t, frame, area);
    }
    if let Some(form) = &panel.save_view {
        render_save_view(form, config, t, frame, area);
    }
}

fn render_detail(
    panel: &QueuePanel,
    t: &TuiTheme,
    links: Option<&LinkState>,
    frame: &mut Frame<'_>,
    area: Rect,
    block_area: Rect,
) {
    let Some(detail) = &panel.detail else {
        return;
    };
    crate::queue_detail_view::render(
        detail,
        &panel.detail_pane,
        &panel.clock,
        panel.spin,
        t,
        links,
        panel.details_focused(),
        frame,
        area,
        block_area,
    );
}

/// The second line of a row: what the clone knows and how long it is snoozed.
fn row_second_line(panel: &QueuePanel, row: &VisibleRow<'_>) -> Option<String> {
    second_line(
        row.row,
        None,
        panel.queue.snooze_of(&row.row.item.key),
        &panel.clock,
    )
}

/// The name prompt of Save as view: the name being typed, the query the view will have with
/// what it asks of the host, and why it cannot be saved yet.
fn render_save_view(
    form: &ViewForm,
    config: &ReviewQueueConfig,
    t: &TuiTheme,
    frame: &mut Frame<'_>,
    area: Rect,
) {
    let width = area.width.saturating_sub(8).min(84);
    let inner_width = usize::from(width.saturating_sub(4)).max(10);
    let label = Style::default().fg(t.muted);
    let mut lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled(" Name:  ", label),
            Span::styled(
                one_line(&form.draft.name),
                Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
            ),
            Span::styled("▏", Style::default().fg(t.accent)),
        ]),
    ];
    for (i, chunk) in wrap_words(&one_line(&form.draft.query), inner_width.saturating_sub(8))
        .into_iter()
        .enumerate()
    {
        let prefix = if i == 0 { " Query: " } else { "        " };
        lines.push(Line::from(vec![
            Span::styled(prefix, label),
            Span::styled(chunk, Style::default().fg(t.ink_secondary)),
        ]));
    }
    let check = form.draft_query_check();
    let mut sentences: Vec<(String, ratatui::style::Color)> = Vec::new();
    if let Some(check) = &check {
        let color = match check {
            QueryCheck::Problem(_) => t.crit,
            QueryCheck::CustomSearch => t.info,
            QueryCheck::Involvement | QueryCheck::Snoozed => t.muted,
        };
        sentences.push((check.sentence().to_string(), color));
    }
    if let Some(problem) = form.draft_name_problem(&config.views) {
        sentences.push((problem, t.crit));
    } else if let Some(notice) = form.notice.as_ref().filter(|notice| notice.is_error) {
        sentences.push((notice.text.clone(), t.crit));
    }
    lines.push(Line::raw(""));
    for (sentence, color) in sentences {
        for chunk in wrap_words(&sentence, inner_width) {
            lines.push(Line::styled(
                format!(" {chunk}"),
                Style::default().fg(color),
            ));
        }
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        " Enter: save the view · Esc: cancel",
        Style::default().fg(t.muted),
    ));
    let height = u16::try_from(lines.len() + 2)
        .unwrap_or(u16::MAX)
        .min(area.height);
    let popup = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines).style(t.surface_style()).block(
            Block::default()
                .title(format!(" {SAVE_AS_VIEW} "))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(t.border_focus)),
        ),
        popup,
    );
}

/// The status line: the account's login, then how fresh the view is.
fn status_text(panel: &QueuePanel, view: &ViewQuery) -> String {
    let logins: Vec<String> = panel
        .queue
        .accounts(view)
        .iter()
        .filter_map(|account| account.login.as_ref())
        .map(|login| format!("@{}", one_line(login)))
        .collect();
    let status = panel.queue.status_line(view, &panel.clock);
    if logins.is_empty() {
        status
    } else {
        format!("{} · {status}", logins.join(", "))
    }
}

/// What an empty view says. The view of snoozed rows asks no host, so `r` is not offered
/// there.
fn empty_text(count: Option<usize>, filtered: bool, snoozed: bool) -> &'static str {
    match count {
        None | Some(0) if snoozed => "No pull request is snoozed. z on a row snoozes it.",
        None => "Nothing listed yet. r fetches the queue.",
        Some(_) if filtered => "No pull request of this view matches the filter.",
        Some(_) => "No pull request waits in this view.",
    }
}

/// The view tabs. When they do not all fit, the line starts late enough for the selected tab
/// to be seen, and `‹` says that tabs are left out before it.
fn view_tabs(panel: &QueuePanel, t: &TuiTheme, hits: &HitMap, inner: Rect) -> Line<'static> {
    let texts: Vec<String> = panel
        .views
        .iter()
        .map(|(view, query)| {
            let count = panel
                .queue
                .count(query, None)
                .map(|count| format!(" {count}"))
                .unwrap_or_default();
            format!("{}{count}", clipped_line(&view.name, 40))
        })
        .collect();
    if texts.is_empty() {
        return Line::raw(" ");
    }
    let widths: Vec<usize> = texts.iter().map(|text| text.width() + 2).collect();
    let selected = panel.view.min(texts.len().saturating_sub(1));
    // From tab `from` to the selected one, with the separators and the lead in front.
    let reach = |from: usize| {
        let lead = if from > 0 { 3 } else { 1 };
        lead + widths[from..=selected].iter().sum::<usize>() + 3 * (selected - from)
    };
    let mut first = 0;
    while first < selected && reach(first) > usize::from(inner.width) {
        first += 1;
    }
    let mut spans = if first > 0 {
        vec![Span::styled(" ‹ ", Style::default().fg(t.muted))]
    } else {
        vec![Span::raw(" ")]
    };
    let mut x = inner.x + if first > 0 { 3 } else { 1 };
    for (i, text) in texts.into_iter().enumerate().skip(first) {
        if i > first {
            spans.push(Span::styled(" │ ", Style::default().fg(t.border)));
            x = x.saturating_add(3);
        }
        let style = if i == panel.view {
            Style::default()
                .fg(t.on_accent)
                .bg(t.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(t.ink_secondary)
        };
        let width = u16::try_from(widths[i]).unwrap_or(u16::MAX);
        if x < inner.right() {
            hits.add(
                Rect {
                    x,
                    y: inner.y,
                    width: width.min(inner.right().saturating_sub(x)),
                    height: 1,
                },
                Hit::QueueView(i),
            );
        }
        x = x.saturating_add(width);
        spans.push(Span::styled(format!(" {text} "), style));
    }
    Line::from(spans)
}

/// As wide as the word before the filter.
const FILTER_INDENT: &str = "         ";

fn filter_line(panel: &QueuePanel, t: &TuiTheme, hits: &HitMap, inner: Rect) -> Line<'static> {
    hits.add(
        Rect {
            y: inner.y + 1,
            height: 1,
            ..inner
        },
        Hit::QueueFilter,
    );
    let mut spans = vec![Span::styled(
        " Filter: ",
        Style::default().fg(if panel.filter_editing {
            t.accent
        } else {
            t.muted
        }),
    )];
    if panel.filter.is_empty() && !panel.filter_editing {
        spans.push(Span::styled(
            "f or / filters by text and qualifiers, such as ci:failing or repo:acme/app · ? lists them",
            Style::default().fg(t.muted),
        ));
    } else {
        spans.extend(panel.filter_help.spans(panel.filter_editing, t));
        if panel.filter_editing {
            spans.push(Span::styled("▏", Style::default().fg(t.accent)));
            if panel.filter.is_empty() {
                spans.push(Span::styled(
                    format!(" {TYPING_HINT}"),
                    Style::default().fg(t.muted),
                ));
            }
        }
    }
    Line::from(spans)
}

/// The rows of `list`'s height from the scroll position that keeps the cursor in view, each
/// its line of facts and the local line beneath it when there is one.
#[allow(clippy::too_many_arguments)]
fn render_rows(
    panel: &QueuePanel,
    rows: &[VisibleRow<'_>],
    accounts: &[AccountStatus],
    t: &TuiTheme,
    hits: &HitMap,
    frame: &mut Frame<'_>,
    list: Rect,
    track: Rect,
) {
    let height = usize::from(list.height);
    if height == 0 {
        return;
    }
    let cursor = panel.cursor.min(rows.len() - 1);
    let row_height = |row: &VisibleRow<'_>| 1 + usize::from(row_second_line(panel, row).is_some());
    // The scroll moves only as far as it takes to keep the cursor's row whole in view.
    let mut scroll = panel.scroll.get().min(cursor);
    let mut used: usize = rows[scroll..=cursor].iter().map(row_height).sum();
    while used > height && scroll < cursor {
        used -= row_height(&rows[scroll]);
        scroll += 1;
    }
    panel.scroll.set(scroll);

    let mut lines = Vec::with_capacity(height);
    let mut shown = 0;
    let mut y = list.y;
    for (i, row) in rows.iter().enumerate().skip(scroll) {
        if lines.len() >= height {
            break;
        }
        let viewer = accounts
            .iter()
            .find(|a| a.host.eq_ignore_ascii_case(&row.row.item.key.host))
            .and_then(|a| a.login.as_deref())
            .unwrap_or_default();
        let selected = i == cursor;
        let mut first = row_line(
            row,
            viewer,
            selected,
            &panel.clock,
            t,
            usize::from(list.width),
        );
        if selected {
            first = fill_row(first, t.cursor_style(), list.width);
        }
        lines.push(first);
        let mut tall = 1;
        if let Some(local) = row_second_line(panel, row)
            && lines.len() < height
        {
            let local = one_line(&local);
            // The badge of a pull request that moved on since it was opened here stands out.
            let mut spans = vec![Span::raw("      ")];
            let rest = match local.strip_prefix(CHANGED_SINCE_OPENED) {
                Some(rest) => {
                    spans.push(Span::styled(
                        CHANGED_SINCE_OPENED,
                        Style::default().fg(t.info).add_modifier(Modifier::BOLD),
                    ));
                    rest.to_string()
                }
                None => local,
            };
            spans.push(Span::styled(rest, Style::default().fg(t.muted)));
            let mut second = Line::from(spans);
            if selected {
                second = fill_row(second, t.cursor_style(), list.width);
            }
            lines.push(second);
            tall = 2;
        }
        hits.add_row(list, y, tall, Hit::DialogItem(i));
        y = y.saturating_add(tall);
        shown += 1;
    }
    panel.page.set(shown.max(1));
    frame.render_widget(Paragraph::new(lines).style(t.surface_style()), list);
    render_scrollbar(
        frame,
        t,
        track,
        Style::default().fg(t.border_focus),
        rows.len(),
        shown,
        scroll,
    );
}

/// One row's line of facts: repository and number, title, author, draft marker, size, CI,
/// threads, why the viewer is on it and how long ago it changed. `?` in front marks a row the
/// view could not tell belongs.
fn row_line(
    row: &VisibleRow<'_>,
    viewer: &str,
    selected: bool,
    clock: &Clock,
    t: &TuiTheme,
    width: usize,
) -> Line<'static> {
    let item = &row.row.item;
    let muted = Style::default().fg(t.muted);
    // Each fact with how readily it is left out where the row is narrow (beside the
    // details): the highest first, so a row is never cut in the middle of a word.
    let mut facts: Vec<(u8, String, Style)> = Vec::new();
    if item.is_draft {
        facts.push((
            0,
            "draft".to_string(),
            Style::default().fg(t.status_question),
        ));
    }
    let bot = if item.author.is_bot { " (bot)" } else { "" };
    facts.push((
        3,
        format!("@{}{bot}", clipped_line(&item.author.login, 24)),
        Style::default().fg(t.ink_secondary),
    ));
    facts.push((4, size_text(item.size.as_ref()), muted));
    let ci_color = match item.ci {
        Known::Known(CiRollup::Passing) => t.good,
        Known::Known(CiRollup::Failing) => t.crit,
        Known::Known(CiRollup::Pending) => t.warn,
        _ => t.muted,
    };
    facts.push((
        1,
        ci_badge(&item.ci).to_string(),
        Style::default().fg(ci_color),
    ));
    let threads_color = match &item.threads {
        Known::Known(threads) if threads.unresolved > 0 => t.warn,
        _ => t.muted,
    };
    facts.push((
        2,
        threads_text(&item.threads),
        Style::default().fg(threads_color),
    ));
    facts.push((6, why_text(item, viewer), Style::default().fg(t.info)));
    facts.push((5, clock.short(item.updated_at), muted));
    facts.retain(|(_, text, _)| !text.is_empty());

    let lead_width = 3 + 2 + clipped_line(&item.key.label(), 32).width() + 2;
    let facts_width = |facts: &[(u8, String, Style)]| -> usize {
        facts.iter().map(|(_, t, _)| 2 + t.width()).sum()
    };
    while lead_width + facts_width(&facts) + 12 > width
        && let Some(drop) = facts
            .iter()
            .enumerate()
            .filter(|(_, (rank, ..))| *rank > 0)
            .max_by_key(|(_, (rank, ..))| *rank)
            .map(|(at, _)| at)
    {
        facts.remove(drop);
    }
    let mut right: Vec<Span<'static>> = Vec::new();
    for (_, text, style) in facts {
        right.push(Span::raw("  "));
        right.push(Span::styled(text, style));
    }

    let lead = if selected { " ▸ " } else { "   " };
    let mark = if row.uncertain { "? " } else { "  " };
    let label = clipped_line(&item.key.label(), 32);
    let right_width: usize = right.iter().map(|span| span.content.width()).sum();
    let fixed = lead.width() + mark.width() + label.width() + 2;
    let room = width.saturating_sub(fixed + right_width).max(12);
    let title = clipped_line(&item.title, room.saturating_sub(1));
    let pad = room.saturating_sub(title.width());

    let mut spans = vec![
        Span::raw(lead),
        Span::styled(
            mark,
            Style::default().fg(t.warn).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            label,
            Style::default().fg(t.accent).add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(title, Style::default().fg(t.ink)),
        Span::raw(" ".repeat(pad)),
    ];
    spans.extend(right);
    Line::from(spans)
}

/// The keys of the footer, each text a click can press.
type FooterKeys = Vec<(&'static str, Option<Action>)>;

/// The keys of the footer of the rows, in at most `width` columns where they can be: in a
/// narrow panel the arrows go first, then "bring back" is said shorter.
fn row_keys(
    panel: &QueuePanel,
    selected: Option<&QueueItemKey>,
    kind: QueueFrame,
    width: usize,
) -> FooterKeys {
    let close = match kind {
        QueueFrame::Overlay => "Esc: close",
        QueueFrame::Picker => "q: quit",
    };
    if panel.filter_editing {
        return vec![
            (" ? filters · Tab completes · ", None),
            ("Enter: keep the filter", None),
            (" · ", None),
            ("Esc: clear it", None),
            (" ", None),
        ];
    }
    if panel.save_view.is_some() {
        return vec![(" Enter: save the view · Esc: cancel ", None)];
    }
    if panel.details_focused() {
        return vec![
            (" ↑↓ scroll the details · Tab back to the rows · ", None),
            ("Enter: open", Some(Action::Confirm)),
            (" · p hide them · ", None),
            (close, Some(Action::Cancel)),
            (" ", None),
        ];
    }
    let details: &'static str = if panel.detail_hidden {
        "p details · "
    } else if panel.detail_shown() {
        "Tab details · p hide · "
    } else {
        ""
    };
    let snoozed = match selected {
        Some(key) => panel.queue.snooze_of(key).is_some(),
        None => panel.shows_snoozed(),
    };
    let keys = |moves: &'static str, snooze: &'static str, details: &'static str| -> FooterKeys {
        vec![
            (moves, None),
            ("Enter: open", Some(Action::Confirm)),
            (" · [ ] view · f filter · S save · E views · ", None),
            (snooze, None),
            (details, None),
            ("r: refresh", Some(Action::QueueRefresh)),
            (" · ", None),
            (close, Some(Action::Cancel)),
            (" ", None),
        ]
    };
    let fits = |keys: &FooterKeys| {
        keys.iter()
            .map(|(text, _)| text.chars().count())
            .sum::<usize>()
            <= width
    };
    let (snooze, short) = if snoozed {
        ("u bring back · ", "u back · ")
    } else {
        ("z snooze · ", "z snooze · ")
    };
    // The details' keys go before anything else, where there is no room for all.
    [
        keys(" ↑↓ move · ", snooze, details),
        keys(" ", snooze, details),
        keys(" ↑↓ move · ", short, details),
        keys(" ", short, details),
        keys(" ↑↓ move · ", snooze, ""),
        keys(" ", snooze, ""),
        keys(" ↑↓ move · ", short, ""),
    ]
    .into_iter()
    .find(fits)
    .unwrap_or_else(|| keys(" ", short, ""))
}

fn off_keys(kind: QueueFrame) -> FooterKeys {
    let close = match kind {
        QueueFrame::Overlay => "Esc: close",
        QueueFrame::Picker => "q: quit",
    };
    vec![
        (" ", None),
        ("Enter: turn the queue on", Some(Action::Confirm)),
        (" · ", None),
        (close, Some(Action::Cancel)),
        (" ", None),
    ]
}

fn render_footer(
    t: &TuiTheme,
    hits: &HitMap,
    frame: &mut Frame<'_>,
    inner: Rect,
    y: u16,
    keys: &FooterKeys,
) {
    let spans: Vec<Span<'static>> = keys
        .iter()
        .map(|(text, action)| {
            let style = if action.is_some() {
                Style::default().fg(t.accent)
            } else {
                Style::default().fg(t.muted)
            };
            Span::styled(*text, style)
        })
        .collect();
    let area = Rect {
        y,
        height: 1,
        ..inner
    };
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    hits.add_segments(area.x, y, area.right(), keys);
}

/// What the queue does, shown while it is off. Nothing is asked of any host until it is on.
fn render_off(
    t: &TuiTheme,
    notice: Option<&str>,
    frame: &mut Frame<'_>,
    body: Rect,
    kind: QueueFrame,
) {
    let width = usize::from(body.width).saturating_sub(6).max(20);
    let mut lines = vec![
        Line::raw(""),
        Line::styled(
            "   The Review Queue is off.",
            Style::default().fg(t.ink).add_modifier(Modifier::BOLD),
        ),
        Line::raw(""),
    ];
    let paragraphs = [
        "It lists the open pull requests that wait for your review, across repositories: \
         review requests for you and your teams, pull requests you reviewed that moved on, and \
         your own. Views and a filter slice the list, also by what is known locally: unresolved \
         threads, local drafts, review progress.",
        "Turning it on saves [review_queue] enabled = true. The queue then asks GitHub with your \
         gh login (or the token you configured) when it opens and its listing is older than \
         refresh_after_minutes, and keeps the listing in review_queue.json in your state \
         directory. Nothing is asked before you turn it on.",
    ];
    for paragraph in paragraphs {
        for chunk in wrap_words(paragraph, width) {
            lines.push(Line::styled(
                format!("   {chunk}"),
                Style::default().fg(t.ink_secondary),
            ));
        }
        lines.push(Line::raw(""));
    }
    let hint = match kind {
        QueueFrame::Overlay => {
            "   Enter turns it on. The switch is also in Settings (,), under Review Queue."
        }
        QueueFrame::Picker => "   Enter turns it on.",
    };
    lines.push(Line::styled(hint, Style::default().fg(t.accent)));
    // Why the last attempt to turn it on did not (the settings file could not be read).
    if let Some(notice) = notice {
        lines.push(Line::raw(""));
        for (i, chunk) in wrap_words(notice, width).into_iter().enumerate() {
            let prefix = if i == 0 { " ! " } else { "   " };
            lines.push(Line::styled(
                format!("{prefix}{chunk}"),
                Style::default().fg(t.warn),
            ));
        }
    }
    // Only Enter or the footer's "Enter: turn the queue on" turns it on: a click on the text
    // that explains what turning it on does is not consent to it.
    frame.render_widget(Paragraph::new(lines), body);
}

/// The question before a row of another repository is opened over unsaved text.
fn render_confirm(pending: &PendingOpen, t: &TuiTheme, frame: &mut Frame<'_>, area: Rect) {
    let width = area.width.saturating_sub(8).min(72);
    let inner_width = usize::from(width.saturating_sub(4)).max(10);
    let mut lines = vec![Line::raw("")];
    for chunk in wrap_words(
        &format!(
            "Opening {} switches to {}. This review has text that is not saved:",
            one_line(&pending.key.label()),
            pending.clone.display()
        ),
        inner_width,
    ) {
        lines.push(Line::styled(
            format!(" {chunk}"),
            Style::default().fg(t.ink),
        ));
    }
    for draft in &pending.drafts {
        lines.push(Line::styled(
            format!("   • {draft}"),
            Style::default().fg(t.ink_secondary),
        ));
    }
    lines.push(Line::raw(""));
    let button = |label: &'static str, selected: bool, danger: bool| {
        let color = if danger { t.crit } else { t.ink };
        let style = if selected {
            Style::default()
                .fg(color)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            Style::default().fg(color)
        };
        Span::styled(format!(" {label} "), style)
    };
    lines.push(Line::from(vec![
        Span::raw("   "),
        button("Stay", !pending.discard_selected, false),
        Span::raw("   "),
        button("Discard and open", pending.discard_selected, true),
    ]));
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        " Tab: switch · Enter: choose · Esc: stay",
        Style::default().fg(t.muted),
    ));
    let height = u16::try_from(lines.len() + 2)
        .unwrap_or(u16::MAX)
        .min(area.height);
    let popup = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines).style(t.surface_style()).block(
            Block::default()
                .title(" Open another repository? ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(t.warn)),
        ),
        popup,
    );
}

/// The question how long to snooze a row.
fn render_snooze(pending: &PendingSnooze, t: &TuiTheme, frame: &mut Frame<'_>, area: Rect) {
    let width = area.width.saturating_sub(8).min(72);
    let inner_width = usize::from(width.saturating_sub(4)).max(10);
    let mut lines = vec![Line::raw("")];
    for chunk in wrap_words(
        &format!(
            "Hide {} from the queue's views until it changes on the host, or until tomorrow. \
             The Snoozed view lists it meanwhile. Nothing is sent to the host.",
            one_line(&pending.key.label())
        ),
        inner_width,
    ) {
        lines.push(Line::styled(
            format!(" {chunk}"),
            Style::default().fg(t.ink),
        ));
    }
    lines.push(Line::raw(""));
    let button = |label: &'static str, selected: bool| {
        let style = if selected {
            Style::default()
                .fg(t.ink)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            Style::default().fg(t.ink)
        };
        Span::styled(format!(" {label} "), style)
    };
    lines.push(Line::from(vec![
        Span::raw("   "),
        button("Until it changes (c)", !pending.tomorrow_selected),
        Span::raw("   "),
        button("Until tomorrow (t)", pending.tomorrow_selected),
    ]));
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        " Tab: switch · Enter: choose · Esc: cancel",
        Style::default().fg(t.muted),
    ));
    let height = u16::try_from(lines.len() + 2)
        .unwrap_or(u16::MAX)
        .min(area.height);
    let popup = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(lines).style(t.surface_style()).block(
            Block::default()
                .title(" Snooze ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(t.border_focus)),
        ),
        popup,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use glintdiff_core::review_queue::sample::{SampleQueue, sample_clock, sample_queue};

    fn enabled() -> ReviewQueueConfig {
        ReviewQueueConfig {
            enabled: true,
            ..ReviewQueueConfig::default()
        }
    }

    /// A panel over the sample `state` whose details are hidden, so nothing is read: the
    /// tests of the details show them.
    fn panel(state: SampleQueue) -> QueuePanel {
        let mut panel = QueuePanel::new(
            sample_queue(state),
            &AppConfig {
                review_queue: enabled(),
                ..AppConfig::default()
            },
        );
        panel.clock = sample_clock();
        panel.detail_hidden = true;
        panel
    }

    #[test]
    fn a_filter_narrows_the_rows_in_memory_and_keeps_the_last_good_one_while_typed() {
        let mut panel = panel(SampleQueue::Rows);
        assert_eq!(panel.rows().len(), 4);
        for ch in "repo:acme/app".chars() {
            assert!(
                panel
                    .handle(QueueMsg::FilterChar(ch), &enabled())
                    .is_empty()
            );
        }
        assert_eq!(panel.rows().len(), 2);
        for ch in " ci".chars() {
            panel.handle(QueueMsg::FilterChar(ch), &enabled());
        }
        assert!(panel.filter_error.is_none());
        let before: Vec<_> = panel
            .rows()
            .iter()
            .map(|row| row.row.item.key.clone())
            .collect();
        // `ci:` does not parse yet: the rows stay those of the last filter that did.
        panel.handle(QueueMsg::FilterChar(':'), &enabled());
        assert!(panel.filter_error.is_some());
        let after: Vec<_> = panel
            .rows()
            .iter()
            .map(|row| row.row.item.key.clone())
            .collect();
        assert_eq!(after, before);
        panel.handle(QueueMsg::FilterClear, &enabled());
        assert_eq!(panel.rows().len(), 4);
        assert!(panel.filter_error.is_none());
    }

    /// Types into `panel` as the terminal does: each key through the key map.
    fn press(panel: &mut QueuePanel, code: KeyCode) {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        if let Some(msg) = map_key(key, panel, true) {
            let effects = panel.handle(msg, &enabled());
            assert!(effects.is_empty(), "{code:?} asked for {effects:?}");
        }
    }

    fn type_in(panel: &mut QueuePanel, text: &str) {
        for ch in text.chars() {
            press(panel, KeyCode::Char(ch));
        }
    }

    #[test]
    fn a_question_mark_lists_every_filter_and_tab_completes_without_asking_a_host() {
        let mut panel = panel(SampleQueue::Rows);
        // From the rows, too.
        press(&mut panel, KeyCode::Char('?'));
        assert!(panel.filter_editing && panel.filter_help.is_open());
        press(&mut panel, KeyCode::Tab);
        assert_eq!(panel.filter, "ci:");
        assert!(panel.filter_help.said(true).is_none(), "it is being typed");
        press(&mut panel, KeyCode::Char('f'));
        press(&mut panel, KeyCode::Tab);
        assert_eq!(panel.filter, "ci:failing ");
        assert!(!panel.filter_help.is_open());

        // The arrows choose while the list shows and Enter takes what is chosen.
        type_in(&mut panel, "repo:");
        let cursor = panel.cursor;
        press(&mut panel, KeyCode::Down);
        press(&mut panel, KeyCode::Down);
        press(&mut panel, KeyCode::Up);
        assert_eq!(panel.cursor, cursor, "the rows stay");
        press(&mut panel, KeyCode::Enter);
        assert_eq!(panel.filter, "ci:failing repo:acme/app ");
        assert!(panel.filter_editing);
        let shown: Vec<_> = panel
            .rows()
            .iter()
            .map(|row| row.row.item.key.number)
            .collect();
        assert_eq!(shown, [398]);

        // With the list closed they move the rows again, and Enter keeps the filter.
        press(&mut panel, KeyCode::Enter);
        assert!(!panel.filter_editing);
        assert_eq!(panel.filter, "ci:failing repo:acme/app ");
        // After a filter that is not typed to its end the list is for the next one.
        panel.set_filter("draft".to_string());
        press(&mut panel, KeyCode::Char('?'));
        assert_eq!(panel.filter, "draft ");
        assert!(panel.filter_help.is_open());
    }

    /// The rows wait while a term is typed. Once the line is left they are those of the filter
    /// it says, as far as that can be read.
    #[test]
    fn enter_on_a_term_that_is_not_done_shows_the_rows_of_the_rest() {
        for (typed, backspaces, rows) in [
            ("ci:fail", 0, 4),
            ("repo:acme", 0, 4),
            ("is:dra", 0, 4),
            ("repo:acme/app threads:un", 0, 2),
            ("ci:failing", 3, 4),
            ("repo:acme/app \"refresh", 0, 2),
        ] {
            let mut panel = panel(SampleQueue::Rows);
            press(&mut panel, KeyCode::Char('f'));
            type_in(&mut panel, typed);
            for _ in 0..backspaces {
                press(&mut panel, KeyCode::Backspace);
            }
            press(&mut panel, KeyCode::Enter);
            assert!(!panel.filter_editing, "{typed}");
            assert_eq!(panel.rows().len(), rows, "{typed}");
            assert!(panel.filter_error.is_some(), "{typed}");
        }
    }

    #[test]
    fn a_question_mark_can_still_be_typed() {
        let mut panel = panel(SampleQueue::Rows);
        press(&mut panel, KeyCode::Char('f'));
        assert!(!panel.filter_help.is_open(), "the empty line shows a hint");
        type_in(&mut panel, "why?");
        assert_eq!(panel.filter, "why?");
        press(&mut panel, KeyCode::Char(' '));
        type_in(&mut panel, "??");
        assert_eq!(panel.filter, "why? ?");
    }

    #[test]
    fn escape_closes_the_list_before_it_clears_the_filter() {
        let mut panel = panel(SampleQueue::Rows);
        press(&mut panel, KeyCode::Char('f'));
        type_in(&mut panel, "ci:f");
        assert!(panel.filter_help.is_open());
        press(&mut panel, KeyCode::Esc);
        assert!(!panel.filter_help.is_open());
        assert_eq!(panel.filter, "ci:f");
        // What is typed is judged as it stands now, and Tab completes it all the same.
        assert!(panel.filter_help.said(true).is_some());
        press(&mut panel, KeyCode::Esc);
        assert!(panel.filter.is_empty() && !panel.filter_editing);
    }

    #[test]
    fn tab_puts_a_mistake_right() {
        let mut panel = panel(SampleQueue::Rows);
        press(&mut panel, KeyCode::Char('f'));
        type_in(&mut panel, "repo:acme/app ci:failed ");
        assert_eq!(
            panel.filter_help.sentence(true).as_deref(),
            Some(
                "\"failed\" is not something ci: knows. It knows passing, failing, pending and \
                 none. Did you mean ci:failing? Tab writes it."
            )
        );
        // The rows are the ones of what can be read.
        assert_eq!(panel.rows().len(), 2);
        press(&mut panel, KeyCode::Tab);
        assert_eq!(panel.filter, "repo:acme/app ci:failing ");
        assert_eq!(panel.rows().len(), 1);
        assert!(panel.filter_error.is_none());
    }

    #[test]
    fn a_click_on_a_line_of_the_list_takes_it_and_the_wheel_moves_through_it() {
        let list = [Hit::Dialog, Hit::DialogItem(2), Hit::FilterList];
        assert!(click(&list).is_none(), "nothing under the list is pressed");
        assert!(matches!(
            click(&[
                Hit::DialogItem(2),
                Hit::FilterList,
                Hit::FilterSuggestion(1)
            ]),
            Some(QueueMsg::FilterTake(Some(1)))
        ));
        assert!(matches!(
            wheel(&list, true)[..],
            [QueueMsg::FilterListStep { down: true }]
        ));
        let mut panel = panel(SampleQueue::Rows);
        press(&mut panel, KeyCode::Char('?'));
        panel.handle(QueueMsg::FilterTake(Some(1)), &enabled());
        assert_eq!(panel.filter, "threads:");
    }

    #[test]
    fn a_row_without_a_clone_says_so_and_opens_nothing() {
        let mut panel = panel(SampleQueue::Rows);
        panel.cursor = 3;
        let key = panel.selected_key().unwrap();
        assert_eq!(key.label(), "acme/infra #77");
        assert_eq!(
            panel.handle(QueueMsg::Activate, &enabled()),
            vec![QueueEffect::FindRepository(key.clone())]
        );
        // A second Enter while it is looked up asks nothing more.
        assert!(panel.handle(QueueMsg::Activate, &enabled()).is_empty());
        let effects = panel.handle(
            QueueMsg::Found {
                key: key.clone(),
                clone: None,
                recent: true,
            },
            &enabled(),
        );
        assert!(effects.is_empty());
        assert_eq!(
            panel.notice.as_deref(),
            Some(
                "acme/infra has no clone among the repositories GlintDiff has opened: open \
                 GlintDiff in its folder, then open acme/infra #77 from the queue."
            )
        );
        assert_eq!(panel.rows().len(), 4, "the row stays");
    }

    #[test]
    fn the_question_about_unsaved_text_starts_on_stay() {
        let mut panel = panel(SampleQueue::Rows);
        let key = panel.selected_key().unwrap();
        panel.ask_before_open(key.clone(), PathBuf::from("/repos/app"), vec!["text"]);
        assert!(panel.handle(QueueMsg::ConfirmAnswer, &enabled()).is_empty());
        assert!(panel.confirm.is_none());

        panel.ask_before_open(key.clone(), PathBuf::from("/repos/app"), vec!["text"]);
        panel.handle(QueueMsg::ConfirmToggle, &enabled());
        assert_eq!(
            panel.handle(QueueMsg::ConfirmAnswer, &enabled()),
            vec![QueueEffect::Open {
                key,
                clone: PathBuf::from("/repos/app"),
                confirmed: true
            }]
        );
    }
}
