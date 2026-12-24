//! The preview card of an issue or pull request link in the desktop app.
//!
//! Every link the app draws reports the pointer resting on it (`El::on_link_hover`, through
//! [`crate::links_ui`] and the Markdown of descriptions and comments), and the card appears
//! next to the link's line, anchored under it and flipped above it where there is no room.
//! It goes when the pointer leaves the link, when the link scrolls away, while a button is
//! held (a drag selecting text), and on `Esc`. What it says, when its details are fetched and
//! what is kept comes from `glintdiff-core::link_preview`, which the terminal app draws from
//! too; the fetch runs on a thread of its own and the poll applies its outcome.
//!
//! A row of the list on Home shows the card of its pull request too, once the pointer has rested
//! on it ([`AppState::rest_on_home_row`]). That card is made from what the list and the details
//! already know, so going over the rows asks no host, and it stays away from the row whose
//! details are beside it.

use std::time::{Duration, Instant};

use glintdiff_core::autolinks::template_host;
use glintdiff_core::link_preview::{
    CardBody, FetchSetup, LinkCardFetch, LinkCardFetches, LinkPreviews, LinkTarget, PreviewCard,
    StateTone, local_card,
};
use glintdiff_core::review_queue::QueueItemKey;
use rune::{Align, El, PointerEvent, Side, Tx, col, el, row, text};
use rune_kit::Kit;

use crate::AppState;
use crate::filter_ui::FilterField;
use crate::theme::GuiTheme;

/// The key of the card.
pub const LINK_CARD_KEY: &str = "link-card";
/// How wide the card is drawn, in points.
const CARD_WIDTH: f32 = 380.0;

/// The card of the window: the link under the pointer, where its line box is, and the
/// fetches on their way.
#[derive(Debug, Default)]
pub struct LinkCardUi {
    pub previews: LinkPreviews,
    /// The hovered link's line box, `[left, top, width, height]` in window points.
    pub rect: Option<[f32; 4]>,
    pub fetches: LinkCardFetches,
    /// Whether the last poll found a card to show.
    shown: bool,
    /// The row of Home the pointer is on.
    row: Option<RowUnderPointer>,
    /// How far the rows of Home were scrolled when they last said so.
    rows_scrolled: f32,
}

/// The row of Home the pointer is on.
#[derive(Debug)]
struct RowUnderPointer {
    index: usize,
    key: QueueItemKey,
    /// Its card was taken down, or it is not to have one: none until the pointer leaves it.
    quiet: bool,
}

impl AppState {
    /// The card target of the link to `url`, as the review's links and settings read it.
    pub fn link_card_target(&self, url: &str) -> Option<LinkTarget> {
        let jira_host = self
            .app_config
            .atlassian
            .base_url
            .as_deref()
            .and_then(template_host);
        LinkTarget::from_url(
            url,
            &self.external.links,
            jira_host.as_deref(),
            self.app_config.github.host.as_deref(),
        )
    }

    /// The pointer moved onto the link to `url` with its line box `rect`, or off a link
    /// (`None`). A link that is no issue or pull request has no card.
    pub fn hover_link(&mut self, url: Option<&str>, rect: Option<[f32; 4]>, tx: &mut Tx) {
        let now = Instant::now();
        // A button held down is a drag selecting text: the card stays out of its way.
        let target = url
            .filter(|_| !tx.pressing())
            .and_then(|url| self.link_card_target(url))
            .filter(|target| !self.home_details_are_of(target));
        match target {
            Some(target) => {
                self.link_card.row = None;
                let local = local_card(
                    &target,
                    &self.external,
                    Some(&self.queue.queue),
                    Some(&self.home.pane.details),
                );
                self.link_card.previews.hover(Some(target), local, now);
                self.link_card.rect = rect;
            }
            // The pointer went from the link to a row, which has said so already.
            None if self.link_card.row.is_some() => {}
            None => {
                self.link_card.previews.hover(None, None, now);
                self.link_card.rect = None;
            }
        }
        if let Some(wait) = self.link_card.previews.next_wake(now) {
            tx.wake_after(wait + Duration::from_millis(1));
        }
    }

    /// Whether the details beside the rows of Home are those of `target`: a card would only say
    /// again what is around the link.
    fn home_details_are_of(&self, target: &LinkTarget) -> bool {
        self.shows_home_queue()
            && self
                .home_selected()
                .is_some_and(|shown| target.is_queue_item(&shown.row.item.key))
    }

    /// The pointer moved over the row of Home at `index`. The row's card is due once it has
    /// rested there; moving on within the row changes nothing.
    pub(crate) fn rest_on_home_row(&mut self, index: usize, at: PointerEvent, tx: &mut Tx) {
        let Some(shown) = self.queue.shown.get(index) else {
            return;
        };
        let key = &shown.row.item.key;
        let same = |under: &RowUnderPointer| under.index == index && under.key == *key;
        if !self.link_card.row.as_ref().is_some_and(same) {
            self.link_card.row = Some(RowUnderPointer {
                index,
                key: key.clone(),
                quiet: false,
            });
            let target = LinkTarget::of_queue_item(&shown.row.item);
            let details = local_card(
                &target,
                &self.external,
                Some(&self.queue.queue),
                Some(&self.home.pane.details),
            );
            match details {
                Some(details) => {
                    let now = Instant::now();
                    self.link_card.previews.rest_on(target, details, now);
                    // At the pointer: a row is far wider than the card.
                    self.link_card.rect = Some([at.window_x, at.window_y - at.y, 1.0, at.h]);
                    if let Some(wait) = self.link_card.previews.next_wake(now) {
                        tx.wake_after(wait + Duration::from_millis(1));
                    }
                }
                None => self.quiet_row_card(),
            }
        }
        if at.pressing || !self.row_card_may_show() {
            self.quiet_row_card();
        }
        tx.live_only();
    }

    /// The pointer left the row of Home of `key`.
    pub(crate) fn leave_home_row(&mut self, key: &QueueItemKey) {
        if self
            .link_card
            .row
            .as_ref()
            .is_some_and(|row| row.key == *key)
        {
            self.quiet_row_card();
            self.link_card.row = None;
        }
    }

    /// The rows of Home were scrolled to `offset`: whatever is under the pointer now came there
    /// by itself. Returns whether that took a card down.
    pub(crate) fn home_rows_scrolled(&mut self, offset: f32) -> bool {
        if (self.link_card.rows_scrolled - offset).abs() <= 0.5 {
            return false;
        }
        self.link_card.rows_scrolled = offset;
        let shown = self.link_card.previews.is_showing(Instant::now());
        self.quiet_row_card();
        shown
    }

    /// No card for the row under the pointer until the pointer has left it.
    pub(crate) fn quiet_row_card(&mut self) {
        if let Some(row) = &mut self.link_card.row
            && !row.quiet
        {
            row.quiet = true;
            self.link_card.previews.dismiss();
            self.link_card.rect = None;
        }
    }

    /// For the scene: the card of the row at `index`, drawn at `rect`.
    pub(crate) fn home_row_card_scene(&mut self, index: usize, rect: [f32; 4]) {
        let Some(shown) = self.queue.shown.get(index) else {
            return;
        };
        let target = LinkTarget::of_queue_item(&shown.row.item);
        let details = local_card(
            &target,
            &self.external,
            Some(&self.queue.queue),
            Some(&self.home.pane.details),
        );
        self.link_card
            .previews
            .peek(target, details, Instant::now());
        self.link_card.rect = Some(rect);
    }

    /// Whether the row under the pointer is still the row it was and may have a card: nothing
    /// lies over the list, what can be typed into its filter line neither, and its details are
    /// not beside it.
    fn row_card_may_show(&self) -> bool {
        let Some(row) = &self.link_card.row else {
            return false;
        };
        self.shows_home_queue()
            && !self.settings.open
            && !self.dialog_open()
            && self.filter_list(FilterField::Line).is_none()
            && !self.home.shows_detail()
            && (self.home.narrow() || self.home.cursor != row.index)
            && self
                .queue
                .shown
                .get(row.index)
                .is_some_and(|shown| shown.row.item.key == row.key)
    }

    /// What a link's details are fetched with: the review's, or with no review open (the
    /// details on Home) the settings alone, and then only in a state that asks
    /// hosts (a window, or a test with its own providers), never in a headless render.
    pub(crate) fn link_fetch_setup(&self) -> Option<FetchSetup> {
        match &self.workspace {
            Some(ws) => Some(ws.link_fetch_setup(&self.app_config, self.external.links.github())),
            None => self
                .queue
                .providers
                .is_some()
                .then(|| FetchSetup::without_review(&self.app_config)),
        }
    }

    /// Takes the card down (`Esc`). Returns whether one was on screen: a link only hovered,
    /// whose card the dwell has not shown yet, leaves `Esc` to what else it does.
    pub fn dismiss_link_card(&mut self) -> bool {
        let shown = self.link_card.previews.is_showing(Instant::now());
        self.quiet_row_card();
        self.link_card.rect = None;
        self.link_card.previews.dismiss();
        shown
    }

    /// Whether a card is up, or will be once the pointer has rested long enough.
    pub fn link_card_hovered(&self) -> bool {
        self.link_card.previews.hovered().is_some()
    }

    /// Applies the outcomes of the fetches that ended and starts the fetch of a link the
    /// pointer has rested on long enough. Called from the poll; returns whether the card
    /// may look different.
    pub fn poll_link_cards(&mut self, tx: &mut Tx) -> bool {
        let now = Instant::now();
        let mut changed = false;
        if self.link_card.row.as_ref().is_some_and(|row| !row.quiet) && !self.row_card_may_show() {
            self.quiet_row_card();
        }
        for (url, outcome) in self.link_card.fetches.poll() {
            changed |= self.link_card.previews.answer(&url, outcome, now);
        }
        // With nothing to fetch with, nothing is marked asked.
        if let Some(setup) = self.link_fetch_setup()
            && !self.link_card.fetches.is_full()
            && let Some(target) = self.link_card.previews.due(now)
        {
            // The card shows itself, loading, from now on.
            changed = true;
            let waker = self.repository.waker();
            self.link_card
                .fetches
                .push(LinkCardFetch::start(target, setup, move || {
                    if let Some(wake) = waker {
                        wake();
                    }
                }));
        } else if !self.link_card.fetches.is_full()
            && let Some(wait) = self.link_card.previews.next_wake(now)
        {
            // While every fetch slot is taken, the end of one wakes the window instead.
            tx.wake_after(wait + Duration::from_millis(1));
        }
        // The card appears at the dwell, also one with nothing to fetch (no provider).
        let shown = self.link_card.previews.card(now, &self.clock).is_some();
        changed |= shown != self.link_card.shown;
        self.link_card.shown = shown;
        changed
    }
}

/// The colour of a state badge in `theme`.
fn tone_color(theme: &GuiTheme, tone: StateTone) -> rune::Color {
    match tone {
        StateTone::Open => theme.good,
        StateTone::Draft | StateTone::Neutral => theme.muted,
        StateTone::Merged => theme.accent_secondary,
        StateTone::Closed => theme.crit,
    }
}

/// The card's contents.
pub fn card_body(card: &PreviewCard, s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let mut heading = row().w_full().gap(8.0).items_center().child(
        text(card.heading())
            .key("link-card-heading")
            .font(theme.small(kit))
            .color(theme.accent)
            .grow(1.0),
    );
    if let Some(state) = card.state() {
        let color = tone_color(theme, state.tone());
        heading = heading.child(
            el().key("link-card-state")
                .px(6.0)
                .py(1.0)
                .radius(4.0)
                .fill(color.alpha(0.18))
                .border(1.0, color)
                .child(
                    text(state.label().to_string())
                        .font(theme.small(kit))
                        .color(theme.ink),
                ),
        );
    }
    let mut body = col().w_full().gap(6.0).child(heading);
    if !card.title().is_empty() {
        body = body.child(
            text(card.title().to_string())
                .key("link-card-title")
                .wrap()
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        );
    }
    let meta = card.meta_lines(&s.clock);
    if !meta.is_empty() {
        let mut lines = col().w_full().gap(2.0);
        for line in meta {
            lines = lines.child(
                text(line)
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.ink_secondary),
            );
        }
        body = body.child(lines);
    }
    if !card.excerpt().is_empty() {
        body = body.child(
            text(card.excerpt().to_string())
                .key("link-card-excerpt")
                .wrap()
                .font(theme.small(kit))
                .color(theme.ink),
        );
    }
    if let Some(note) = card.note() {
        let color = match card.body {
            CardBody::Loading => theme.muted,
            _ => theme.warn,
        };
        body = body.child(
            text(note.to_string())
                .key("link-card-note")
                .wrap()
                .font(theme.small(kit))
                .color(color),
        );
    }
    body.child(
        text(card.url())
            .key("link-card-url")
            .wrap_anywhere()
            .font(theme.small(kit))
            .color(theme.muted),
    )
}

/// Mounts the card over the window while a link is hovered and its card is due.
pub fn mount_link_card(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let Some(card) = s.link_card.previews.card(Instant::now(), &s.clock) else {
        return;
    };
    let Some([x, y, w, h]) = s.link_card.rect else {
        return;
    };
    overlays.push(
        col()
            .key(LINK_CARD_KEY)
            .w(CARD_WIDTH)
            .padding(12.0)
            .radius(8.0)
            .fill(theme.panel)
            .border(1.0, theme.border_focus)
            .shadow(4.0, 16.0, theme.scrim)
            .child(card_body(&card, s, theme, kit))
            // Under the link, above it near the bottom of the window: never over it.
            .anchored_rect([x, y, w.max(1.0), h], Side::Bottom, Align::Start, 6.0),
    );
}
