//! The details of the pull request chosen on Home: what it is, why the reviewer is on it, who
//! reviews it, its checks, the issues it is about and its description. They are read from its
//! host alone, so a pull request with no clone here can be looked at before anything is
//! fetched.
//!
//! - **They are read off the UI thread.** [`DetailFetch`] reads one pull request at a time on
//!   a thread of its own, always the one chosen last, and [`DetailCache`] keeps what it read,
//!   in memory only. Choosing a row asks only when the cache says it must; the pane shows what
//!   the row already knows meanwhile ([`DetailView`]). The view is built when the choice, the
//!   rows or an answer change, never in a frame.
//! - **A headless render never asks a host.** Like the queue, the details are fetched only by
//!   a state that has providers ([`AppState::with_review_queue`] or a test's
//!   [`AppState::with_review_queue_providers`]).

use glintdiff_core::issues::StateCategory;
use glintdiff_core::review_queue::detail::{
    CheckOutcome, DetailCache, DetailFetch, DetailStatus, DetailView,
};
use glintdiff_core::review_queue::text::{clipped_line, local_line, one_line};
use rune::{Cursor, El, ScrollSpec, Tx, col, row, text};
use rune_kit::Kit;
use rune_kit::syntax::SyntaxTheme;

use crate::AppState;
use crate::description_ui;
use crate::links_ui::link_label;
use crate::markdown_ui;
use crate::theme::GuiTheme;

/// Rune key of the details of the chosen pull request.
pub const HOME_DETAIL_KEY: &str = "home-detail";
/// Rune key of the scrolling part of the details, below their pinned head.
pub const HOME_DETAIL_SCROLL_KEY: &str = "home-detail-scroll";
/// Rune key of what the details say while they are not the latest.
pub const HOME_DETAIL_STATUS_KEY: &str = "home-detail-status";
/// Rune key of the details' Open button.
pub const HOME_OPEN_KEY: &str = "home-open";
/// Rune key of the details' Open in browser button.
pub const HOME_BROWSER_KEY: &str = "home-browser";
/// Rune key of the details' Snooze or Bring back button.
pub const HOME_SNOOZE_KEY: &str = "home-snooze";
/// Rune key of the button that goes back from the details to the rows in a narrow window.
pub const HOME_BACK_KEY: &str = "home-back";

/// What was read about pull requests, and the one the pane shows.
#[derive(Default)]
pub struct HomeDetail {
    /// What was read about the pull requests asked about.
    pub(crate) details: DetailCache,
    /// The thread that reads them, once one was asked about.
    fetch: Option<DetailFetch>,
    /// The details of the chosen row, built when they or the row change.
    pub(crate) detail: Option<DetailView>,
    /// The description of [`Self::detail`] cut at its alerts, for the renderer.
    document: markdown_ui::Document,
}

impl AppState {
    // ----- The details --------------------------------------------------------------------

    /// Asks for the selected row's details when the cache says they must be read, and builds
    /// what the pane shows again.
    pub(crate) fn sync_queue_detail(&mut self) {
        if !self.shows_home_queue() {
            return;
        }
        let Some(row) = self.home_selected().map(|shown| shown.row.clone()) else {
            self.home.pane.detail = None;
            self.home.pane.document = markdown_ui::Document::default();
            return;
        };
        let now = self.clock.now();
        if self.review_queue_enabled()
            && self.queue.providers.is_some()
            && self.home.pane.details.wants(&row, now)
        {
            self.request_queue_detail(&row);
        }
        self.rebuild_queue_detail();
    }

    fn request_queue_detail(&mut self, row: &glintdiff_core::review_queue::QueueRow) {
        let Some(providers) = self.queue.providers.clone() else {
            return;
        };
        let waker = self.repository.waker();
        let config = self.app_config.clone();
        let waits = self.background.waits();
        let now = self.clock.now();
        let pane = &mut self.home.pane;
        // A fetch that ended since the last poll answers what it left and makes way for a new
        // one, so this request is not answered with its end.
        if let Some(gone) = pane.fetch.take_if(|fetch| !fetch.is_alive()) {
            for answer in gone.poll() {
                pane.details.apply(answer, now);
            }
        }
        let fetch = pane
            .fetch
            .get_or_insert_with(|| DetailFetch::start(move || providers(&config), waker));
        pane.details.use_issue_links(&self.app_config.issue_links);
        fetch.request(pane.details.request(row));
        if !waits {
            return;
        }
        // A state that waits for its answers (a test) has this one when the call returns.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let key = &row.item.key;
        loop {
            let now = self.clock.now();
            let pane = &mut self.home.pane;
            let Some(fetch) = &pane.fetch else {
                break;
            };
            // Read before the answers: once it is gone, `poll` answers what it left.
            let alive = fetch.is_alive();
            for answer in fetch.poll() {
                pane.details.apply(answer, now);
            }
            if !alive {
                pane.fetch = None;
            }
            let loading = pane.details.get(key).is_some_and(|entry| entry.loading);
            if !loading || std::time::Instant::now() > deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        self.share_host_holds();
    }

    /// The details that are being read, while Home shows: the selected row's when they are on
    /// their way, else another's.
    pub(crate) fn queue_detail_activity(&self) -> Option<glintdiff_core::activity::Activity> {
        let pane = &self.home.pane;
        if !self.shows_home_queue() {
            return None;
        }
        let selected = self
            .home_selected()
            .map(|shown| &shown.row.item.key)
            .filter(|key| pane.details.get(key).is_some_and(|entry| entry.loading));
        let key = selected.or_else(|| {
            pane.details
                .loading()
                .min_by(|a, b| (&a.repo_path, a.number).cmp(&(&b.repo_path, b.number)))
        })?;
        Some(glintdiff_core::activity::Activity::reading_details(
            &format!("{}#{}", key.repo_path, key.number),
        ))
    }

    /// Tells the link cards about a host the details found out of reach, and the details
    /// about one the link cards found signed out or out of reach ([`glintdiff_core::link_preview::HostHold`]).
    /// Returns whether a hold went either way, which can change what the details or a card
    /// say.
    pub(crate) fn share_host_holds(&mut self) -> bool {
        let to_details = self.link_card.previews.take_holds();
        let wall = self.clock.now();
        for hold in &to_details {
            self.home.pane.details.hold(hold, wall);
        }
        let to_cards = self.home.pane.details.take_holds();
        let now = std::time::Instant::now();
        for hold in &to_cards {
            self.link_card.previews.hold(hold, now);
        }
        if !to_details.is_empty() && self.shows_home_queue() {
            self.rebuild_queue_detail();
        }
        !to_details.is_empty() || !to_cards.is_empty()
    }

    fn rebuild_queue_detail(&mut self) {
        let now = self.clock.now();
        let shown = self
            .home_selected()
            .map(|shown| (shown.row.clone(), shown.viewer.clone()));
        let pane = &mut self.home.pane;
        pane.details.use_issue_links(&self.app_config.issue_links);
        let detail =
            shown.map(|(row, viewer)| DetailView::build(&row, &mut pane.details, &viewer, now));
        let old_key = pane.detail.as_ref().map(|d| &d.key);
        if detail.as_ref().map(|d| &d.key) != old_key {
            self.home.scroll.detail_top = true;
        }
        let same_text = match (&pane.detail, &detail) {
            (Some(old), Some(new)) => old.description == new.description,
            (None, None) => true,
            _ => false,
        };
        if !same_text {
            pane.document = detail
                .as_ref()
                .map(|detail| description_ui::document_of(&detail.description))
                .unwrap_or_default();
        }
        pane.detail = detail;
    }

    /// Takes the answers that arrived. Returns whether the details shown changed.
    pub(crate) fn poll_queue_details(&mut self) -> bool {
        let pane = &mut self.home.pane;
        let Some(fetch) = &pane.fetch else {
            return false;
        };
        // Read before the answers: a fetch seen gone here has answered, in this `poll`,
        // every request it left, and the next one starts a new thread.
        let alive = fetch.is_alive();
        let answers = fetch.poll();
        if !alive {
            pane.fetch = None;
        }
        if answers.is_empty() {
            return false;
        }
        let now = self.clock.now();
        for answer in answers {
            pane.details.apply(answer, now);
        }
        self.sync_queue_detail();
        true
    }

    /// The `[github]` settings changed: what failed may work now. The fetch is dropped,
    /// since it builds its providers from the settings it started with, and the next request
    /// starts one with the settings as saved.
    pub(crate) fn queue_details_reset(&mut self) {
        let pane = &mut self.home.pane;
        pane.fetch = None;
        pane.details.cancel_loading();
        pane.details.forget_failures();
        self.sync_queue_detail();
    }

    /// Home was left or the queue was turned off: the request on its way is dropped. What
    /// was read stays in memory for the next time.
    pub(crate) fn queue_details_dropped(&mut self) {
        let enabled = self.review_queue_enabled();
        let pane = &mut self.home.pane;
        pane.fetch = None;
        pane.details.cancel_loading();
        if !enabled {
            pane.details = DetailCache::default();
            pane.detail = None;
            pane.document = markdown_ui::Document::default();
        }
    }
}

/// The colour of a state's category.
fn state_color(category: StateCategory, theme: &GuiTheme) -> rune::Color {
    match category {
        StateCategory::Open | StateCategory::Started => theme.good,
        StateCategory::Done => theme.accent,
        StateCategory::Canceled => theme.crit,
        StateCategory::Unknown => theme.muted,
    }
}

/// A heading of the details.
fn heading(label: &'static str, theme: &GuiTheme, kit: &Kit) -> El {
    text(label)
        .font(theme.section_heading(kit))
        .color(theme.muted)
}

/// The details of the selected pull request: its header and actions, pinned, and below them
/// what it is, who reviews it, its checks, the issues it is about and its description.
pub(crate) fn render_detail(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    syn: &SyntaxTheme,
    narrow: bool,
) -> El {
    let page = &s.home.pane;
    let mut pane = col()
        .key(HOME_DETAIL_KEY)
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(theme.panel);
    if narrow {
        pane = pane.child(
            row().w_full().px(12.0).pt(10.0).child(
                row()
                    .key(HOME_BACK_KEY)
                    .role("button")
                    .label("Back to the rows")
                    .help("Back to the rows (Esc)")
                    .px(8.0)
                    .py(3.0)
                    .radius(5.0)
                    .fill(theme.bg)
                    .border(1.0, theme.border_subtle)
                    .on_press(|st: &mut AppState| st.show_home_rows())
                    .child(text("‹ Rows").font(theme.small(kit)).color(theme.accent)),
            ),
        );
    }
    let Some(detail) = &page.detail else {
        return pane.child(
            col().w_full().padding(16.0).child(
                text("Select a pull request to see its details.")
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.muted),
            ),
        );
    };
    let small = theme.small(kit);

    // The header and the actions stay in place while the rest scrolls.
    let mut head = col()
        .w_full()
        .padding(14.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    link_label(one_line(&detail.label), Some(&detail.url), theme)
                        .font(theme.mono_small(kit))
                        .color(theme.ink_secondary),
                )
                .child(
                    row()
                        .px(6.0)
                        .radius(4.0)
                        .border(1.0, state_color(detail.state.category, theme))
                        .child(
                            text(one_line(detail.state.label()))
                                .font(small)
                                .color(state_color(detail.state.category, theme)),
                        ),
                ),
        )
        .child(
            text(clipped_line(&detail.title, 200))
                .key("home-detail-title")
                .wrap()
                .font(theme.ui_semibold(kit))
                .color(theme.ink)
                .selectable(true),
        )
        .child(
            text(format!(
                "@{} · {} · updated {}",
                clipped_line(&detail.author, 40),
                clipped_line(&detail.branches, 120),
                s.clock.short(detail.updated_at)
            ))
            .wrap()
            .font(small)
            .color(theme.ink_secondary),
        );
    if let Some(sentence) = detail.status_sentence() {
        let color = match detail.status {
            DetailStatus::Outdated(_) | DetailStatus::Unavailable(_) => theme.warn,
            _ => theme.muted,
        };
        let said = text(sentence.clone())
            .key(HOME_DETAIL_STATUS_KEY)
            .wrap()
            .grow(1.0)
            .min_w(0.0)
            .font(small)
            .color(color);
        // While they are read, the loader every other external call shows beside it.
        let line = match (&detail.status, s.queue_detail_activity()) {
            (DetailStatus::Loading | DetailStatus::Refreshing, Some(activity)) => row()
                .w_full()
                .gap(6.0)
                .center_y()
                .role("status")
                .label(sentence)
                .child(crate::activity_ui::mark(&activity, theme, kit))
                .child(said),
            _ => row().w_full().child(said),
        };
        head = head.child(line);
    }
    let key = detail.key.clone();
    let snoozed = s.queue.queue.snooze_of(&key).is_some();
    let action = |key: &'static str, label: String, help: &'static str| {
        row()
            .key(key)
            .role("button")
            .label(label)
            .help(help)
            .px(10.0)
            .py(4.0)
            .gap(6.0)
            .center_y()
            .radius(6.0)
            .fill(theme.bg)
            .border(1.0, theme.border)
            .cursor(Cursor::Pointer)
    };
    // The key that does the same stands beside the word.
    let hint = |key: &'static str, color| text(key).font(small).color(color).a11y_hidden();
    let mut actions = row().w_full().gap(8.0).center_y().child(
        action(
            HOME_OPEN_KEY,
            format!("Open {}", detail.label),
            "Open it for review in its clone (Enter)",
        )
        .px(12.0)
        .fill(theme.accent)
        .border(1.0, theme.accent)
        .on_press({
            let key = key.clone();
            move |st: &mut AppState| st.open_review_queue_row(&key)
        })
        .child(
            text("Open")
                .font(theme.ui_semibold(kit))
                .color(theme.on_accent),
        )
        .child(hint("↵", theme.on_accent)),
    );
    let (word, letter, help) = if snoozed {
        ("Bring back", "u", "Back into its views (u)")
    } else {
        (
            "Snooze",
            "z",
            "Hide it until it changes or until tomorrow (z)",
        )
    };
    actions = actions.child(
        action(HOME_SNOOZE_KEY, word.to_string(), help)
            .on_press(move |st: &mut AppState| {
                if snoozed {
                    st.unsnooze_review_queue_row(&key);
                } else {
                    st.ask_snooze_review_queue_row(&key);
                }
            })
            .child(text(word).font(theme.ui(kit)).color(theme.ink))
            .child(hint(letter, theme.muted)),
    );
    if !detail.url.is_empty() {
        let url = detail.url.clone();
        actions = actions.child(
            action(
                HOME_BROWSER_KEY,
                "Open in browser".to_string(),
                "Open it on its host (o)",
            )
            .on_press(move |st: &mut AppState, tx: &mut Tx| st.open_link(&url, tx))
            .child(text("Browser").font(theme.ui(kit)).color(theme.ink))
            .child(hint("o", theme.muted)),
        );
    }
    head = head.child(actions);

    // What it is.
    let fact = |label: &'static str, value: String| {
        row()
            .w_full()
            .gap(8.0)
            .child(text(label).w(96.0).font(small).color(theme.muted))
            .child(
                text(value)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0)
                    .font(small)
                    .color(theme.ink),
            )
    };
    let mut facts = col().key("home-detail-facts").w_full().gap(4.0);
    if !detail.why.is_empty() {
        facts = facts.child(fact("Why you", detail.why.clone()));
    }
    if !detail.size.is_empty() {
        facts = facts.child(fact("Size", detail.size.clone()));
    }
    facts = facts
        .child(fact("Checks", detail.checks.clone()))
        .child(fact("Threads", detail.threads.clone()));
    // As its row says it, also while the review is open and goes on under Home.
    let chosen = s
        .home_selected()
        .filter(|shown| shown.row.item.key == detail.key);
    let here = match chosen {
        Some(shown) => local_line(&shown.row, s.pull_request_files_done(&shown.row)),
        None => detail.local.clone(),
    };
    if let Some(here) = here {
        facts = facts.child(fact("Here", here));
    }
    if !detail.labels.is_empty() {
        facts = facts.child(fact("Labels", detail.labels.join(", ")));
    }

    let mut body = col().w_full().padding(14.0).gap(12.0).child(facts);

    // Who reviews it.
    if detail.decision.is_some() || !detail.reviewers.is_empty() {
        let mut reviews = col()
            .key("home-detail-reviewers")
            .w_full()
            .gap(4.0)
            .child(heading("REVIEWS", theme, kit));
        if let Some(decision) = detail.decision {
            reviews = reviews.child(text(decision).font(small).color(theme.ink));
        }
        for reviewer in &detail.reviewers {
            reviews = reviews.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(
                        text(reviewer.name.clone())
                            .truncate()
                            .min_w(0.0)
                            .font(small)
                            .color(theme.ink),
                    )
                    .child(
                        text(reviewer.status.clone())
                            .font(small)
                            .color(theme.ink_secondary),
                    ),
            );
        }
        body = body.child(reviews);
    }

    // The checks of its head commit.
    if !detail.check_lines.is_empty() {
        let mut checks = col()
            .key("home-detail-checks")
            .w_full()
            .gap(3.0)
            .child(heading("CHECKS", theme, kit));
        for check in &detail.check_lines {
            let (glyph, color) = match check.outcome {
                CheckOutcome::Passed => ("✓", theme.good),
                CheckOutcome::Failed => ("✗", theme.crit),
                CheckOutcome::Pending => ("•", theme.warn),
                CheckOutcome::Neutral => ("–", theme.muted),
            };
            checks = checks.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(text(glyph).font(theme.mono_small(kit)).color(color))
                    .child(
                        text(check.name.clone())
                            .truncate()
                            .min_w(0.0)
                            .font(small)
                            .color(theme.ink),
                    ),
            );
        }
        body = body.child(checks);
    }

    // The issues it closes or names.
    if !detail.linked_issues.is_empty() {
        let mut issues = col()
            .key("home-detail-issues")
            .w_full()
            .gap(3.0)
            .child(heading("ISSUES", theme, kit));
        for issue in &detail.linked_issues {
            let mut line = row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    row().px(5.0).radius(4.0).fill(theme.hunk_bg).child(
                        text(issue.badge.clone())
                            .font(theme.mono_small(kit))
                            .color(theme.hunk_fg),
                    ),
                )
                .child(
                    link_label(issue.display_key.clone(), issue.url.as_deref(), theme)
                        .font(small)
                        .color(theme.ink),
                );
            if let Some(title) = &issue.title {
                line = line.child(
                    text(title.clone())
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0)
                        .font(small)
                        .color(theme.ink_secondary),
                );
            }
            if let Some(state) = &issue.state {
                line = line.child(
                    text(one_line(state.label()))
                        .font(small)
                        .color(state_color(state.category, theme)),
                );
            }
            issues = issues.child(line);
        }
        body = body.child(issues);
    }

    for note in &detail.notes {
        body = body.child(text(*note).wrap().font(small).color(theme.muted));
    }

    // The description, as the host wrote it, prepared.
    if let Some(description) = description_ui::render_description(
        &detail.description,
        &page.document,
        "home-description",
        theme,
        kit,
        syn,
    ) {
        body = body.child(
            col()
                .w_full()
                .gap(4.0)
                .child(heading("DESCRIPTION", theme, kit))
                .child(description),
        );
    }

    pane.child(head).child(
        kit.scroll_bar(
            col()
                .key(HOME_DETAIL_SCROLL_KEY)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(body),
        ),
    )
}
