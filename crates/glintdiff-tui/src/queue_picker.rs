//! `glintdiff queue`: the Review Queue on the whole screen, before any repository is open.
//!
//! The picker is the same [`QueuePanel`] the overlay draws, with a host of its own instead of
//! a review: there is no review whose text a switch could lose, and opening a row fetches its
//! pull request in the clone that was found and hands it to the review session
//! ([`PickerEffect::Review`]). [`QueuePicker::update`] reads and writes nothing; the loop in
//! `runtime.rs` carries the effects out, as it does for a review.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;

use glintdiff_core::activity::Activity;
use glintdiff_core::config::AppConfig;
use glintdiff_core::pull_request::{OpenStage, OpenedPullRequest};
use glintdiff_core::review_queue::QueueItemKey;
use glintdiff_core::review_queue::detail::DetailRequest;
use glintdiff_core::review_queue::run::{LocalRequest, QueueRequest};

use glintdiff_core::review_queue::view_settings::{SavedViews, ViewForm};

use crate::mouse::HitMap;
use crate::queue_view::{self, QueueEffect, QueueFrame, QueueMsg, QueuePanel};
use crate::theme::TuiTheme;

/// What `E` says in the picker, where no review is open for Settings to open over.
pub const EDIT_VIEWS_ELSEWHERE: &str = "Views are edited in Settings, which opens over a review: \
     open one, then press Q and E. Here, S saves the view with the filter as a view of its own.";

/// What the picker was told.
#[derive(Debug)]
pub enum PickerMsg {
    Queue(QueueMsg),
    /// The pull request of the row being opened was fetched, or could not be.
    Opened(Box<Result<OpenedPullRequest, String>>),
    Click {
        column: u16,
        row: u16,
    },
    Wheel {
        column: u16,
        row: u16,
        down: bool,
    },
    /// The settings file was asked to turn the queue on: the sentence the save reports, or
    /// why the queue stays off.
    TurnedOn(Result<String, String>),
    /// The settings file was asked to add the view of Save as view: the form after the
    /// change, and what was saved or why nothing was.
    ViewSaved(Box<ViewForm>, Result<Option<SavedViews>, String>),
    /// `Ctrl-C`.
    Quit,
}

/// What the picker asks its loop to do.
#[derive(Debug)]
pub enum PickerEffect {
    StartRun(QueueRequest),
    StartLocal(LocalRequest),
    SaveSnapshot,
    /// Keep the snoozes in their file.
    SaveSnoozes,
    FindRepository(QueueItemKey),
    /// Read a row's pull request details from its host, on a thread of its own.
    ReadDetail(DetailRequest),
    /// Fetch `key`'s pull request in `clone`.
    Open {
        key: QueueItemKey,
        clone: PathBuf,
    },
    /// Stop the fetch on its way.
    CancelOpen,
    /// Turn the queue on in the settings file, read again first, and answer with
    /// [`PickerMsg::TurnedOn`].
    TurnOn,
    /// Add the draft of Save as view to the views of the settings file, read again first,
    /// and answer with [`PickerMsg::ViewSaved`].
    SaveView(Box<ViewForm>),
    /// Review the fetched pull request in `clone`. The runs are dropped.
    Review {
        clone: PathBuf,
        opened: Box<OpenedPullRequest>,
    },
    /// Leave: the app ends. The runs are dropped.
    Quit,
}

/// The picker's state.
pub struct QueuePicker {
    pub panel: QueuePanel,
    pub config: AppConfig,
    pub theme: TuiTheme,
    pub hits: HitMap,
    /// The row whose pull request is being fetched, and its clone.
    pub opening: Option<(QueueItemKey, PathBuf)>,
}

impl QueuePicker {
    pub fn new(panel: QueuePanel, config: AppConfig, theme: TuiTheme) -> Self {
        Self {
            panel,
            config,
            theme,
            hits: HitMap::default(),
            opening: None,
        }
    }

    /// The picker is on screen: what the overlay asks when it opens. A notice it holds stays,
    /// so the picker that comes back after a review could not be opened says why.
    pub fn shown(&mut self) -> Vec<PickerEffect> {
        let notice = self.panel.notice.take();
        let effects = self.panel.shown(&self.config.review_queue);
        self.panel.notice = notice;
        self.carry_out(effects)
    }

    pub fn update(&mut self, msg: PickerMsg) -> Vec<PickerEffect> {
        match msg {
            PickerMsg::Quit => self.leave(PickerEffect::Quit),
            // A settings file that could not be read is not overwritten: the queue stays off.
            PickerMsg::TurnedOn(Err(sentence)) => {
                self.panel.notice = Some(sentence);
                Vec::new()
            }
            PickerMsg::TurnedOn(Ok(_)) => {
                self.panel.notice = None;
                self.config.review_queue.enabled = true;
                self.panel.configure(&self.config.review_queue);
                self.shown()
            }
            PickerMsg::ViewSaved(form, outcome) => {
                if let Ok(Some(saved)) = &outcome {
                    self.config.review_queue.views = saved.views.clone();
                }
                let effects = self
                    .panel
                    .view_saved(*form, outcome, &self.config.review_queue);
                self.carry_out(effects)
            }
            PickerMsg::Opened(outcome) => {
                let Some((key, clone)) = self.opening.take() else {
                    return Vec::new();
                };
                self.panel.progress = None;
                match *outcome {
                    Ok(opened) => {
                        // "Next in Review Queue" goes on from here in the review.
                        self.panel.opened(key, opened.key.clone(), clone.clone());
                        self.leave(PickerEffect::Review {
                            clone,
                            opened: Box::new(opened),
                        })
                    }
                    Err(error) => {
                        self.panel.notice = Some(error);
                        Vec::new()
                    }
                }
            }
            PickerMsg::Click { column, row } => {
                let hits = self.hits.at(column, row);
                match queue_view::click(&hits) {
                    Some(msg) => self.update(PickerMsg::Queue(msg)),
                    None => Vec::new(),
                }
            }
            PickerMsg::Wheel { column, row, down } => {
                let hits = self.hits.at(column, row);
                let mut effects = Vec::new();
                for msg in queue_view::wheel(&hits, down) {
                    effects.extend(self.update(PickerMsg::Queue(msg)));
                }
                effects
            }
            PickerMsg::Queue(msg) => {
                // While a pull request is fetched, `Esc` stops the fetch and the rows stay
                // where they are; the runs' events still arrive.
                if self.opening.is_some()
                    && !matches!(
                        msg,
                        QueueMsg::Event { .. } | QueueMsg::Found { .. } | QueueMsg::Detail(_)
                    )
                {
                    if matches!(msg, QueueMsg::Close) {
                        self.opening = None;
                        self.panel.progress = None;
                        return vec![PickerEffect::CancelOpen];
                    }
                    return Vec::new();
                }
                let effects = self.panel.handle(msg, &self.config.review_queue);
                self.carry_out(effects)
            }
        }
    }

    fn carry_out(&mut self, effects: Vec<QueueEffect>) -> Vec<PickerEffect> {
        let mut out = Vec::new();
        for effect in effects {
            match effect {
                QueueEffect::StartRun(request) => out.push(PickerEffect::StartRun(request)),
                QueueEffect::StartLocal(request) => out.push(PickerEffect::StartLocal(request)),
                QueueEffect::SaveSnapshot => out.push(PickerEffect::SaveSnapshot),
                QueueEffect::SaveSnoozes => out.push(PickerEffect::SaveSnoozes),
                QueueEffect::FindRepository(key) => out.push(PickerEffect::FindRepository(key)),
                QueueEffect::ReadDetail(request) => out.push(PickerEffect::ReadDetail(request)),
                // On only once the settings file says so: see `PickerMsg::TurnedOn`.
                QueueEffect::TurnOn => out.push(PickerEffect::TurnOn),
                QueueEffect::SaveView(form) => out.push(PickerEffect::SaveView(Box::new(form))),
                // Settings opens over a review, and there is none here.
                QueueEffect::EditViews => {
                    self.panel.notice = Some(EDIT_VIEWS_ELSEWHERE.to_string());
                }
                // No review is open here, so there is no text to lose: the question is never
                // asked.
                QueueEffect::Open { key, clone, .. } => {
                    self.panel.notice = None;
                    self.opening = Some((key.clone(), clone.clone()));
                    self.show_opening(&OpenStage::Preparing.activity(&key.reference()));
                    out.push(PickerEffect::Open { key, clone });
                }
                QueueEffect::Close => out.extend(self.leave(PickerEffect::Quit)),
            }
        }
        out
    }

    /// Says what the fetch of the row being opened is doing now: `activity`, the step it is
    /// at, in the clone it goes to.
    pub fn show_opening(&mut self, activity: &Activity) {
        if let Some((_, clone)) = &self.opening {
            self.panel.progress = Some(format!(
                "{} in {}… Esc stops.",
                activity.label,
                clone.display()
            ));
        }
    }

    /// The picker is left for `then`: the runs stop and what they listed is kept.
    fn leave(&mut self, then: PickerEffect) -> Vec<PickerEffect> {
        let mut out = Vec::new();
        if self.opening.take().is_some() {
            out.push(PickerEffect::CancelOpen);
        }
        self.panel.looking_up = None;
        self.panel.queue.cancel_refresh();
        self.panel.details.cancel_loading();
        if std::mem::take(&mut self.panel.snapshot_dirty) {
            out.push(PickerEffect::SaveSnapshot);
        }
        out.push(then);
        out
    }
}

/// The picker's keys: the panel's, and `Ctrl-C`, which quits.
pub fn map_key(key: KeyEvent, picker: &QueuePicker) -> Option<PickerMsg> {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return Some(PickerMsg::Quit);
    }
    let enabled = picker.config.review_queue.enabled;
    queue_view::map_key(key, &picker.panel, enabled).map(PickerMsg::Queue)
}

/// Draws the picker on the whole frame.
pub fn render(picker: &QueuePicker, frame: &mut Frame<'_>) {
    let area = frame.area();
    picker.hits.begin_frame(area);
    queue_view::render(
        &picker.panel,
        &picker.config.review_queue,
        &picker.theme,
        &picker.hits,
        None,
        frame,
        area,
        QueueFrame::Picker,
    );
}
