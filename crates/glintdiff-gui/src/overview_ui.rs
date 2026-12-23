//! The Overview: what the review on screen is as a whole, how far it is, what is in the way
//! and which file is next. This module holds what the page keeps and does; `overview_view`
//! draws it.
//!
//! What the page says is worked out in `glintdiff_core::overview`. What it needs from the
//! repository beyond the change list ([`OverviewFacts`]) is asked of the worker when the page
//! shows and has not asked since the list was read. [`OverviewPage`] is what can be prepared
//! from the review and its pull request: it is made when one of them changes, never per frame,
//! and holds places in the lists of the state, never copies of what a host sent.

use std::collections::HashMap;
use std::ops::Range;

use glintdiff_core::classify::TriageBucket;
use glintdiff_core::config::AssistantBackend;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::overview::sample::SamplePage;
use glintdiff_core::overview::{
    self, BaseChange, CheckRow, HostState, NextReason, OverviewFacts, ProgressText, ReviewerRow,
    StateLine, SubjectKind, SyncFailure,
};
use glintdiff_core::providers::{ProviderErrorKind, SyncReport};
use glintdiff_core::review_scope::RangePart;
use glintdiff_core::store::CommentState;
use rune::Tx;

use crate::frame_ui::WindowTab;
use crate::worker::{AfterReload, WorkerReq};
use crate::{AppState, InspectorTab};

/// How the last sync of a review ended.
#[derive(Clone, Debug, Default)]
struct LastSync {
    host: HostState,
    issues: Vec<SyncFailure>,
}

/// What the page can show more of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum More {
    OpenThreads,
    ResolvedThreads,
    Comments,
    CommitReferences,
    Checks,
    Description,
}

/// What the Overview keeps.
#[derive(Default)]
pub struct OverviewUi {
    /// `None` until the worker answered for the review on screen.
    pub(crate) facts: Option<OverviewFacts>,
    seq: u64,
    /// Asked for since the change list was read.
    asked: bool,
    /// By review session, in this window only.
    syncs: HashMap<i64, LastSync>,
    more: Vec<More>,
    /// The issue whose text is unfolded, by its key.
    pub(crate) issue_open: Option<String>,
    /// What the review was compared with before another base was asked for that has not
    /// resolved yet.
    base_before: Option<BaseBefore>,
}

/// Where a review had its base from.
#[derive(Clone, Debug)]
struct BaseBefore {
    cli_base: Option<String>,
    remembered: Option<String>,
}

impl OverviewUi {
    /// The change list was read again: what the repository says may be old. What there is
    /// stays on screen until the answer is here, unless it is about another review.
    pub(crate) fn list_arrived(&mut self, another_review: bool) {
        self.asked = false;
        if another_review {
            self.facts = None;
            self.more.clear();
            self.issue_open = None;
        }
    }

    pub(crate) fn shows(&self, more: More) -> bool {
        self.more.contains(&more)
    }

    pub(crate) fn toggle(&mut self, more: More) {
        if self.shows(more) {
            self.more.retain(|shown| *shown != more);
        } else {
            self.more.push(more);
        }
    }
}

/// The files of one group on the page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapGroup {
    pub bucket: TriageBucket,
    /// Indexes into `AppState::entries`.
    pub files: Vec<usize>,
    /// Files of the group that have no card, and how many of those are reviewed.
    pub left_out: usize,
    pub left_out_reviewed: usize,
}

/// One entry of the conversation, as its place in the pull request's lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    Review(usize),
    Comment(usize),
}

/// One issue the review names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueLine {
    pub key: String,
    pub url: Option<String>,
    /// Where it was found, as a sentence.
    pub origin: String,
    pub primary: bool,
    pub pinned: bool,
}

/// What the page shows of the review and its pull request.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OverviewPage {
    /// The file the review goes on with.
    pub next: Option<(usize, NextReason)>,
    pub groups: Vec<MapGroup>,
    /// Lines added and removed by the files that are listed; `None` while they are counted.
    pub size: Option<(u64, u64)>,
    pub author: Option<String>,
    pub merge: Vec<StateLine>,
    pub checks: Vec<CheckRow>,
    pub reviewers: Vec<ReviewerRow>,
    /// Indexes into the pull request's threads.
    pub open_threads: Vec<usize>,
    pub resolved_threads: Vec<usize>,
    /// How they stand; `None` without any.
    pub threads: Option<StateLine>,
    /// Oldest first.
    pub talk: Vec<Said>,
    /// The primary issue first, then those the branch or the pull request names.
    pub issues: Vec<IssueLine>,
    /// Those that only commit messages name.
    pub commit_references: Vec<IssueLine>,
}

/// The most files that get a card. A review of more shows the first of each group and counts
/// the rest.
const MAP_CARDS: usize = 60;
/// The least a group shows of its files when not all have a card.
const MAP_CARDS_PER_GROUP: usize = 6;

impl OverviewPage {
    pub(crate) fn build(s: &AppState) -> Self {
        let bar = s.review_bar_versioned().0;
        let order: Vec<usize> = bar.files.iter().map(|file| file.entry).collect();
        let listed = || order.iter().filter_map(|&at| s.entries.get(at));
        let next = overview::next_up(listed()).map(|next| (order[next.at], next.reason));

        let mut page = Self {
            next,
            groups: map_groups(s, &order),
            size: listed().all(|entry| !entry.stat.stats_pending).then(|| {
                listed().fold((0, 0), |(more, less), entry| {
                    (
                        more + entry.stat.additions as u64,
                        less + entry.stat.deletions as u64,
                    )
                })
            }),
            ..Self::default()
        };
        if let Some(pr) = &s.external.pull_request {
            page.author = overview::author_name(pr);
            page.merge = overview::merge_lines(pr);
            page.checks = overview::check_rows(pr);
            page.reviewers = overview::reviewer_rows(pr);
            (page.resolved_threads, page.open_threads) =
                (0..pr.threads.len()).partition(|&at| pr.threads[at].is_resolved);
            page.threads = overview::threads_line(pr).filter(|_| !pr.threads.is_empty());
            let reviews = pr.discussion.reviews.iter().enumerate();
            let comments = pr.discussion.conversation.iter().enumerate();
            let mut talk: Vec<_> = reviews
                .map(|(at, review)| (review.submitted_at, Said::Review(at)))
                .chain(comments.map(|(at, c)| (c.created_at, Said::Comment(at))))
                .collect();
            talk.sort_by_key(|(when, _)| *when);
            page.talk = talk.into_iter().map(|(_, said)| said).collect();
        }
        for issue in s.external.issue_rows() {
            let line = IssueLine {
                key: issue.key.to_string(),
                url: issue.url.map(str::to_string),
                origin: overview::issue_origin_text(&issue),
                primary: issue.primary,
                pinned: issue.pinned,
            };
            if issue.in_commits {
                page.commit_references.push(line);
            } else {
                page.issues.push(line);
            }
        }
        page
    }
}

/// The groups of the file list with the files in its order.
fn map_groups(s: &AppState, order: &[usize]) -> Vec<MapGroup> {
    let mut groups: Vec<MapGroup> = Vec::new();
    for bucket in &TriageBucket::ALL {
        let files: Vec<usize> = order
            .iter()
            .copied()
            .filter(|&at| {
                s.entries
                    .get(at)
                    .is_some_and(|e| e.effective_bucket == *bucket)
            })
            .collect();
        if !files.is_empty() {
            groups.push(MapGroup {
                bucket: *bucket,
                files,
                left_out: 0,
                left_out_reviewed: 0,
            });
        }
    }
    if order.len() > MAP_CARDS {
        let each = (MAP_CARDS / groups.len().max(1)).max(MAP_CARDS_PER_GROUP);
        for group in &mut groups {
            // One file more would not need the card that counts the rest.
            if group.files.len() > each + 1 {
                let rest = group.files.split_off(each);
                group.left_out = rest.len();
                group.left_out_reviewed = rest
                    .iter()
                    .filter(|&&at| s.entries.get(at).is_some_and(|e| e.is_read()))
                    .count();
            }
        }
    }
    groups
}

/// The narrowest a file's card gets where all of them share one line, where there are more
/// lines, and the widest one grows to.
const CARD_MIN: f32 = 120.0;
const GRID_CARD_MIN: f32 = 146.0;
const CARD_MAX: f32 = 440.0;
const CARD_GAP: f32 = 6.0;
const GROUP_GAP: f32 = 16.0;
/// Between two cards of a grid, whether or not they are of one group: so the cards of one line
/// stand below those of another.
const GRID_GAP: f32 = 10.0;

/// Some cards of one group side by side.
#[derive(Clone, Debug, PartialEq)]
pub struct MapPiece {
    pub group: usize,
    pub cards: Range<usize>,
}

/// A line of the map, whose cards are all `card` wide.
#[derive(Clone, Debug, PartialEq)]
pub struct MapLine {
    pub pieces: Vec<MapPiece>,
    pub card: f32,
    pub card_gap: f32,
    pub group_gap: f32,
}

/// Places groups of `sizes` cards in lines `width` wide. When everything fits on one line, the
/// cards share its width. Otherwise they stand in a grid: a group stays whole on the line it
/// fits on, and one that needs more than a line has lines of its own.
pub fn map_lines(sizes: &[usize], width: f32) -> Vec<MapLine> {
    let cards: usize = sizes.iter().sum();
    let groups = sizes.iter().filter(|&&n| n > 0).count();
    if cards == 0 {
        return Vec::new();
    }
    let filled = || {
        sizes
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, size)| *size > 0)
    };
    let gaps = (cards - groups) as f32 * CARD_GAP + (groups - 1) as f32 * GROUP_GAP;
    let shared = (width - gaps) / cards as f32;
    if shared >= CARD_MIN {
        return vec![MapLine {
            pieces: filled()
                .map(|(group, size)| MapPiece {
                    group,
                    cards: 0..size,
                })
                .collect(),
            card: shared.min(CARD_MAX),
            card_gap: CARD_GAP,
            group_gap: GROUP_GAP,
        }];
    }
    let columns = (((width + GRID_GAP) / (GRID_CARD_MIN + GRID_GAP)) as usize).max(1);
    let line = |pieces| MapLine {
        pieces,
        card: ((width - (columns - 1) as f32 * GRID_GAP) / columns as f32).max(1.0),
        card_gap: GRID_GAP,
        group_gap: GRID_GAP,
    };
    let mut lines: Vec<MapLine> = Vec::new();
    let mut free = 0;
    for (group, size) in filled() {
        if let Some(last) = lines.last_mut().filter(|_| size <= free) {
            last.pieces.push(MapPiece {
                group,
                cards: 0..size,
            });
            free -= size;
            continue;
        }
        for from in (0..size).step_by(columns) {
            let to = (from + columns).min(size);
            lines.push(line(vec![MapPiece {
                group,
                cards: from..to,
            }]));
            free = columns - (to - from);
        }
    }
    lines
}

/// The button beside the one that goes on: a smaller part of the review.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Narrower {
    New,
    Uncommitted,
}

impl AppState {
    /// Asks the worker what the page needs, once per change list and only while it shows.
    /// Returns whether it asked.
    pub(crate) fn ask_for_overview(&mut self) -> bool {
        if self.overview.asked
            || self.tab() != WindowTab::Overview
            || !self.changes_are_listed()
            || self.is_reloading()
            || !self.has_worker()
        {
            return false;
        }
        self.overview.asked = true;
        self.overview.seq += 1;
        let seq = self.overview.seq;
        self.send_worker(WorkerReq::LoadOverview { seq });
        true
    }

    pub(crate) fn overview_arrived(&mut self, seq: u64, facts: OverviewFacts) {
        // An answer for a list that has been read again since is of the review before.
        if seq == self.overview.seq && self.overview.asked {
            self.overview.facts = Some(facts);
        }
    }

    pub fn overview_facts(&self) -> Option<&OverviewFacts> {
        self.overview.facts.as_ref()
    }

    #[doc(hidden)]
    pub fn set_overview_facts(&mut self, facts: OverviewFacts) {
        self.overview.asked = true;
        self.overview.facts = Some(facts);
    }

    fn last_sync(&self) -> Option<&LastSync> {
        self.overview
            .syncs
            .get(&self.workspace.as_ref()?.session.id)
    }

    /// How the last question to the host of the review on screen ended.
    pub fn host_state(&self) -> HostState {
        self.last_sync()
            .map_or(HostState::NotAsked, |sync| sync.host.clone())
    }

    /// Why the details of the issue `key` could not be read by the last sync.
    pub(crate) fn issue_failure(&self, key: &str) -> Option<&SyncFailure> {
        let failed = &self.last_sync()?.issues;
        failed.iter().find(|f| f.issue.as_deref() == Some(key))
    }

    pub(crate) fn keep_sync(&mut self, report: &SyncReport) {
        if let Some(ws) = &self.workspace {
            let sync = LastSync {
                host: report.host.clone(),
                issues: report.failures.clone(),
            };
            self.overview.syncs.insert(ws.session.id, sync);
        }
    }

    /// The sync as a whole did not come about.
    pub(crate) fn sync_failed(&mut self, message: &str) {
        self.set_host_state(HostState::Failed(SyncFailure {
            issue: None,
            kind: ProviderErrorKind::Other,
            retry_at: None,
            message: overview::host_line(message),
        }));
    }

    #[doc(hidden)]
    pub fn set_host_state(&mut self, host: HostState) {
        if let Some(ws) = &self.workspace {
            self.overview.syncs.entry(ws.session.id).or_default().host = host;
        }
    }

    /// The pull request was fetched again: it is the one at its host, which has answered.
    pub(crate) fn pull_request_is_current(&mut self) {
        let at = self.clock.now();
        self.set_host_state(HostState::Answered { at, moved: None });
    }

    /// What the review on screen is. While another one is on its way it is still this one.
    pub fn subject(&self) -> SubjectKind {
        let target = self
            .workspace
            .as_ref()
            .map_or(&self.config.target, |ws| &ws.target);
        SubjectKind::of(target, self.external.pull_request.as_ref())
    }

    /// How far the review is, in a sentence.
    pub fn progress_text(&self) -> ProgressText {
        self.workspace
            .as_ref()
            .map(|ws| {
                let facts = self.overview.facts.as_ref();
                overview::progress_text(&self.summary, &ws.context, facts, &self.clock)
            })
            .unwrap_or_default()
    }

    /// The smaller part of the review the page offers: what is new to the reviewer, else what
    /// is not committed. `None` when it is what shows already.
    pub(crate) fn narrower(&self) -> Option<Narrower> {
        let target = &self.workspace.as_ref()?.target;
        let new_shown = matches!(
            target,
            DiffTarget::SinceLastReview
                | DiffTarget::Range {
                    part: RangePart::SinceReview,
                    ..
                }
        );
        if self.progress_text().news.is_some() && !new_shown {
            return Some(Narrower::New);
        }
        let uncommitted = self.overview.facts.as_ref()?.uncommitted_total;
        (uncommitted > 0 && *target != DiffTarget::UncommittedOnly).then_some(Narrower::Uncommitted)
    }

    pub(crate) fn show_narrower(&mut self, part: Narrower) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let checked_out = ws.target.is_checked_out();
        let target = match part {
            Narrower::Uncommitted => DiffTarget::UncommittedOnly,
            Narrower::New if checked_out => DiffTarget::SinceLastReview,
            Narrower::New => ws.target.with_part(RangePart::SinceReview),
        };
        self.request_target_switch(target);
    }

    // ----- What the page leads to ---------------------------------------------------------

    /// Goes on with the review: opens the file that is next, or the changes when none is left.
    pub fn continue_review(&mut self, tx: &mut Tx) {
        if !self.acts_on_drawn_repository() {
            return;
        }
        if !self.changes_are_listed() || self.is_reloading() {
            self.status_message = Some("The changes are still being listed.".to_string());
            return;
        }
        let next = self.overview_page().next;
        let path = next.and_then(|(at, _)| Some(self.entries.get(at)?.stat.path.clone()));
        match path {
            Some(path) => self.review_file(&path, tx),
            None => self.show_changes(tx),
        }
    }

    /// Opens the changes of the file at `path`.
    pub(crate) fn review_file(&mut self, path: &str, tx: &mut Tx) {
        if !self.acts_on_drawn_repository() {
            return;
        }
        if !self.entries.iter().any(|entry| entry.stat.path == path) {
            self.status_message = Some(format!(
                "{path} is not among the changes that are shown. Show all changes to see it."
            ));
            return;
        }
        self.show_changes(tx);
        self.open_changed_file(path, tx);
    }

    /// Shows the changed files.
    pub(crate) fn show_changes(&mut self, tx: &mut Tx) {
        self.show_tab(WindowTab::Changes, Some(tx));
    }

    /// Opens the commit `oid` in the list of the review's commits, with its message and its
    /// files.
    pub(crate) fn show_commit(&mut self, oid: String, tx: &mut Tx) {
        if self.acts_on_drawn_repository() {
            self.show_commits_of_review(Some(oid), tx);
        }
    }

    /// Shows the review's commits.
    pub(crate) fn show_commits(&mut self, tx: &mut Tx) {
        if self.acts_on_drawn_repository() {
            self.show_commits_of_review(None, tx);
        }
    }

    /// Asks the assistant one of the page's questions, which are about the review and not about
    /// the file that was in the pane last. The answer shows beside the changes.
    pub(crate) fn ask_about_review(&mut self, prompt: &str) {
        if self.acts_on_drawn_repository() {
            self.show_panel(InspectorTab::Assistant);
            self.ask_assistant_in(prompt, self.assistant_context().of_the_review());
        }
    }

    /// Whether the page offers questions: an assistant is set up, and it only answers.
    pub(crate) fn offers_questions(&self) -> bool {
        self.app_config.assistant.is_enabled() && !self.code_mode()
    }

    /// Compares the review with another base. For the checked-out branch the base is
    /// remembered.
    pub(crate) fn compare_with_base(&mut self, base: &str) {
        if !self.acts_on_drawn_repository() {
            return;
        }
        let Some(ws) = &self.workspace else {
            return;
        };
        match overview::compare_with(&ws.target, base) {
            BaseChange::Review(target) => self.request_target_switch(target),
            BaseChange::Remember(base) => self.remember_base(Some(&base)),
        }
    }

    /// Gives the choice of the base back.
    pub(crate) fn forget_base(&mut self) {
        if self.acts_on_drawn_repository() {
            self.remember_base(None);
        }
    }

    fn remember_base(&mut self, base: Option<&str>) {
        let Some(ws) = &self.workspace else {
            return;
        };
        let before = BaseBefore {
            cli_base: self.config.cli_base.clone(),
            remembered: ws.session.base_ref_override.clone(),
        };
        match ws.store.set_base_ref_override(ws.session.id, base) {
            Ok(()) => {
                // Asked for twice in a row, what shows is still the one before the first.
                self.overview.base_before.get_or_insert(before);
                // A base from the command line would come before the one chosen here.
                self.config.cli_base = None;
                self.request_reload(AfterReload::Switched);
            }
            Err(e) => self.status_message = Some(format!("Could not save the base: {e}")),
        }
    }

    /// The base that was asked for is the one the review is compared with now.
    pub(crate) fn base_resolved(&mut self) {
        self.overview.base_before = None;
    }

    /// The base that was asked for did not resolve: the review keeps the one it had, here and
    /// at the next start.
    pub(crate) fn base_not_resolved(&mut self) {
        let Some(before) = self.overview.base_before.take() else {
            return;
        };
        self.config.cli_base = before.cli_base;
        if let Some(ws) = &self.workspace {
            let base = before.remembered.as_deref();
            // Failing that, the base stays stored and the next start says that it is gone.
            let _ = ws.store.set_base_ref_override(ws.session.id, base);
        }
    }

    /// Opens the folder of the working tree in the reviewer's editor.
    pub(crate) fn open_working_tree_in_editor(&mut self) {
        let folder = self.workspace.as_ref().map(|ws| ws.context.workdir.clone());
        if let Some(folder) = folder {
            self.open_folder_in_editor(&folder);
        }
    }

    /// The reviewer's comments that are not settled, as indexes into `all_comments`.
    pub(crate) fn unsettled_comments(&self) -> Vec<usize> {
        (0..self.all_comments.len())
            .filter(|&at| self.all_comments[at].state != CommentState::Resolved)
            .collect()
    }

    /// The question box of the assistant, with the keyboard in it.
    pub(crate) fn ask_something_else(&mut self) {
        self.open_assistant();
    }
}

/// What the host of a canned review last said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SampleHost {
    NotAsked,
    Answered,
    Offline,
    SignedOut,
    RateLimited,
}

impl SampleHost {
    fn state(self) -> HostState {
        let at = overview::sample::now();
        let failed = |kind, retry_at, message: &str| {
            HostState::Failed(SyncFailure {
                issue: None,
                kind,
                retry_at,
                message: message.to_string(),
            })
        };
        match self {
            Self::NotAsked => HostState::NotAsked,
            Self::Answered => HostState::Answered { at, moved: None },
            Self::Offline => failed(ProviderErrorKind::Unreachable, None, "no route to host"),
            Self::SignedOut => failed(ProviderErrorKind::Unauthenticated, None, "401"),
            Self::RateLimited => failed(
                ProviderErrorKind::RateLimited,
                Some(at + chrono::Duration::minutes(23)),
                "rate limit",
            ),
        }
    }
}

/// Puts a canned review on the page, for scenes and tests. The window's repository stays the
/// one that is open: only what the page shows is replaced.
#[doc(hidden)]
pub fn overview_scene(s: &mut AppState, page: SamplePage, host: SampleHost) {
    let review = overview::sample::review(page);
    s.clock = glintdiff_core::comment_time::sample_clock();
    s.palette_open = false;
    s.composer_open = false;
    s.theme_picker_open = false;
    s.about_open = false;
    s.peek_snippet = None;
    s.def_picker = None;
    s.status_message = None;
    s.close_side_form();
    s.app_config.assistant.backend = AssistantBackend::ClaudeCode;
    if let Some(ws) = &mut s.workspace {
        ws.context = review.context;
        ws.target = review.target.clone();
    }
    s.config.target = review.target;
    s.entries = review.entries;
    s.answer_places_changed();
    s.summary = review.summary;
    s.selected_path = None;
    s.focused = None;
    s.nav_rows_changed();
    s.main_file_changed();
    s.set_external(review.external);
    s.all_comments = review.comments;
    s.refresh_comment_bodies();
    s.set_overview_facts(review.facts);
    s.set_host_state(host.state());
    s.show_tab(WindowTab::Overview, None);
}
