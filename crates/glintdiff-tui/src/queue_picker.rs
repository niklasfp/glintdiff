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

use glintdiff_core::config::AppConfig;
use glintdiff_core::pull_request::OpenedPullRequest;
use glintdiff_core::review_queue::QueueItemKey;
use glintdiff_core::review_queue::run::{LocalRequest, QueueRequest};
use glintdiff_core::review_queue::text::one_line;

use crate::mouse::HitMap;
use crate::queue_view::{self, QueueEffect, QueueFrame, QueueMsg, QueuePanel};
use crate::theme::TuiTheme;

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
        down: bool,
    },
    /// The settings file was asked to turn the queue on: the sentence the save reports, or
    /// why the queue stays off.
    TurnedOn(Result<String, String>),
    /// `Ctrl-C`.
    Quit,
}

/// What the picker asks its loop to do.
#[derive(Debug)]
pub enum PickerEffect {
    StartRun(QueueRequest),
    StartLocal(LocalRequest),
    SaveSnapshot,
    FindRepository(QueueItemKey),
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
            PickerMsg::Opened(outcome) => {
                let Some((_, clone)) = self.opening.take() else {
                    return Vec::new();
                };
                self.panel.progress = None;
                match *outcome {
                    Ok(opened) => self.leave(PickerEffect::Review {
                        clone,
                        opened: Box::new(opened),
                    }),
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
            PickerMsg::Wheel { down } => {
                let step = if down {
                    QueueMsg::MoveDown
                } else {
                    QueueMsg::MoveUp
                };
                let mut effects = Vec::new();
                for _ in 0..3 {
                    effects.extend(self.update(PickerMsg::Queue(step.clone())));
                }
                effects
            }
            PickerMsg::Queue(msg) => {
                // While a pull request is fetched, `Esc` stops the fetch and the rows stay
                // where they are; the runs' events still arrive.
                if self.opening.is_some()
                    && !matches!(msg, QueueMsg::Event { .. } | QueueMsg::Found { .. })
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
                QueueEffect::FindRepository(key) => out.push(PickerEffect::FindRepository(key)),
                // On only once the settings file says so: see `PickerMsg::TurnedOn`.
                QueueEffect::TurnOn => out.push(PickerEffect::TurnOn),
                // No review is open here, so there is no text to lose: the question is never
                // asked.
                QueueEffect::Open { key, clone, .. } => {
                    self.panel.notice = None;
                    self.panel.progress = Some(format!(
                        "Fetching {} into {}… Esc stops.",
                        one_line(&key.label()),
                        clone.display()
                    ));
                    self.opening = Some((key.clone(), clone.clone()));
                    out.push(PickerEffect::Open { key, clone });
                }
                QueueEffect::Close => out.extend(self.leave(PickerEffect::Quit)),
            }
        }
        out
    }

    /// The picker is left for `then`: the runs stop and what they listed is kept.
    fn leave(&mut self, then: PickerEffect) -> Vec<PickerEffect> {
        let mut out = Vec::new();
        if self.opening.take().is_some() {
            out.push(PickerEffect::CancelOpen);
        }
        self.panel.looking_up = None;
        self.panel.queue.cancel_refresh();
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
        frame,
        area,
        QueueFrame::Picker,
    );
}
