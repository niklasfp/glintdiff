//! "Open pull request" for `glintdiff-gui`: the prompt (`#`, the File menu, the start page or
//! the command palette), the fetch in the background, and the switch to the review of the
//! fetched pull request.
//!
//! Looking the pull request up and fetching it is `glintdiff_core::pull_request`, shared with
//! the TUI and `--pr`; this module holds the prompt's state and lays it out with Rune.
//!
//! A pull request is fetched into a repository, so the prompt first settles which one:
//!
//! - A number belongs to the repository that is open. Without one, the prompt lists the
//!   repositories opened before and the number is opened in the one that is chosen.
//! - A URL or `owner/repo#123` names its repository. The open repository and then the ones
//!   opened before, the most recent first, are asked whether they have it as a Git remote
//!   (their Git configuration is read on a thread; no network). The first that has it is
//!   opened, the way any repository is opened, and the pull request is fetched there. When
//!   none has it the prompt says what is needed and offers to choose the clone's folder.
//!
//! Nothing is fetched before a repository is settled, and nothing is cloned.

use std::path::PathBuf;

use glintdiff_core::activity::Activity;
use glintdiff_core::config::AppConfig;
use glintdiff_core::pull_request::{
    OpenStage, OpenedPullRequest, PullRequestOpening, PullRequestRef, RepositorySearch,
    reopen_reference, unknown_repository_message,
};
use glintdiff_core::recent::repository_name;
use rune::{El, Key, KeyEvent, TextEdit, Tx, col, el, row, text};
use rune_kit::{Kit, TextInput};

use crate::AppState;
use crate::theme::GuiTheme;

/// Rune key of the prompt's text input, for focusing it when the prompt opens.
pub const OPEN_PR_INPUT_KEY: &str = "open-pr-input";
/// Rune key of the button that opens the folder picker for the clone of a pull request no
/// known repository has.
pub const OPEN_PR_CHOOSE_FOLDER_KEY: &str = "open-pr-choose-folder";
/// Rune key of the list of repositories a number can be opened in.
pub const OPEN_PR_REPOSITORIES_KEY: &str = "open-pr-repositories";

/// Starts opening a pull request in the repository at a path, on a thread of its own.
pub type StartOpening = fn(&std::path::Path, PullRequestRef, &AppConfig) -> PullRequestOpening;

/// State of the "Open pull request" prompt.
pub struct OpenPullRequestUi {
    pub open: bool,
    /// The number, `owner/repo#123` or URL typed so far.
    pub input: TextEdit,
    /// Why the last attempt opened nothing.
    pub error: Option<String>,
    /// The pull request being fetched. The prompt waits for it and `Esc` stops it.
    pub fetching: Option<String>,
    /// The fetch itself, on its own thread.
    opening: Option<PullRequestOpening>,
    /// The step of the fetch the last frame showed, so a poll knows when it changed.
    shown_stage: Option<OpenStage>,
    /// The pull request whose repository is being looked for among the known ones.
    pub searching: Option<String>,
    /// The search itself, on its own thread.
    search: Option<RepositorySearch>,
    /// The pull request the last attempt found no repository for: the prompt offers to
    /// choose the folder of its clone.
    pub unmatched: Option<PullRequestRef>,
    /// While no repository is open: which of the repositories opened before a number is
    /// opened in, by its place in the list.
    pub pick: usize,
    /// The Review Queue suggestion `↑` / `↓` chose, by its place among the suggestions;
    /// `Enter` opens it instead of what was typed.
    pub suggestion: Option<usize>,
    /// The repository that was opened for the pull request being fetched, as the status bar
    /// names it once the review shows.
    pub(crate) opened_in: Option<String>,
    /// Looks the pull request up at its host and fetches it. Tests put a function here that
    /// makes no request.
    pub starter: StartOpening,
}

impl Default for OpenPullRequestUi {
    fn default() -> Self {
        Self {
            open: false,
            input: TextEdit::default(),
            error: None,
            fetching: None,
            opening: None,
            shown_stage: None,
            searching: None,
            search: None,
            unmatched: None,
            pick: 0,
            suggestion: None,
            opened_in: None,
            starter: PullRequestOpening::start,
        }
    }
}

impl AppState {
    /// Opens the prompt, closing whatever other modal is up. Refuses to hide an unsaved
    /// comment or review summary draft.
    pub fn open_pull_request_prompt(&mut self) {
        if self.switch_awaits_answer() || self.quit_awaits_answer() {
            return;
        }
        if self.composer_open && !self.composer_body.text.trim().is_empty() {
            self.status_message = Some(
                "Finish or cancel the comment you are writing before opening a pull request."
                    .to_string(),
            );
            return;
        }
        if self.publish_open && !self.publish_summary.text.trim().is_empty() {
            self.status_message = Some(
                "Finish or cancel the review summary you are writing before opening a pull \
                 request."
                    .to_string(),
            );
            return;
        }
        self.palette_open = false;
        self.composer_open = false;
        self.publish_open = false;
        self.theme_picker_open = false;
        self.about_open = false;
        self.open_pr.open = true;
        self.open_pr.error = None;
        self.open_pr.unmatched = None;
        self.open_pr.pick = 0;
        self.open_pr.suggestion = None;
        // The suggestions come from the queue's snapshot, read now if Home has not been.
        self.review_queue_prompt_opened();
        // In a pull request review the prompt starts with that pull request, so opening it
        // again (which fetches its new commits) is `#` and Enter.
        if self.open_pr.input.text.is_empty()
            && self.workspace.is_some()
            && !self.config.target.is_checked_out()
            && let Some(reference) = reopen_reference(self.external.pull_request.as_ref())
        {
            self.open_pr.input = TextEdit::new(reference);
        }
        self.pending_focus = Some(OPEN_PR_INPUT_KEY);
    }

    /// What the pull request being opened is doing: the step of the fetch, then the switch
    /// to its review until the worker has resolved it. `None` when none is being opened.
    pub fn opening_activity(&self) -> Option<Activity> {
        let reference = self.open_pr.fetching.as_deref()?;
        Some(match &self.open_pr.opening {
            Some(opening) => opening.activity(),
            None if self.is_switching_to_pull_request() => Activity::opening_review(reference),
            // A state that shows a fetch without running one (a scene) is at its first step
            // that asks the host.
            None => glintdiff_core::pull_request::fetch_activity(reference),
        })
    }

    /// Whether the prompt is busy with what was typed: looking for its repository, or
    /// fetching it.
    pub fn open_pull_request_is_busy(&self) -> bool {
        self.open_pr.fetching.is_some() || self.open_pr.search.is_some()
    }

    /// `Enter`: settles the repository of what was typed and starts fetching it there, or
    /// says why it is not a pull request or has no repository. Does nothing while busy.
    pub fn submit_open_pull_request(&mut self) {
        if self.open_pull_request_is_busy() {
            return;
        }
        // A suggestion of the Review Queue that was chosen is what opens.
        if let Some(key) = self
            .open_pr
            .suggestion
            .and_then(|index| self.suggestion_key(index))
        {
            self.open_review_queue_row_from(&key, crate::review_queue_ui::RowOrigin::Prompt);
            return;
        }
        let reference = match self.open_pr.input.text.parse::<PullRequestRef>() {
            Ok(reference) => reference,
            Err(e) => {
                self.open_pr.error = Some(e.to_string());
                return;
            }
        };
        self.open_pr.error = None;
        self.open_pr.unmatched = None;
        if reference.repo.is_some() {
            self.find_repository_for(reference);
        } else if self.workspace.is_some() {
            self.fetch_pull_request_here(reference);
        } else {
            // A number: in the repository chosen from the ones opened before.
            let chosen = self
                .recent_repositories()
                .get(self.open_pr.pick)
                .map(|r| r.path.clone());
            match chosen {
                Some(path) => self.open_recent_repository_for(path, reference),
                None => self.open_pr.error = Some(unknown_repository_message(&reference)),
            }
        }
    }

    /// Fetches `reference` into the repository that is open, with the prompt showing it.
    pub(crate) fn fetch_pull_request_here(&mut self, reference: PullRequestRef) {
        if self.workspace.is_none() || self.open_pr.fetching.is_some() {
            return;
        }
        if !self.open_pr.open {
            self.open_pull_request_prompt();
        }
        self.open_pr.input = TextEdit::new(reference.to_string());
        self.open_pr.error = None;
        self.open_pr.unmatched = None;
        self.open_pr.fetching = Some(reference.to_string());
        let opening = (self.open_pr.starter)(&self.config.repo_path, reference, &self.app_config);
        if let Some(waker) = self.repository.waker() {
            opening.set_notify(waker);
        }
        self.open_pr.shown_stage = Some(opening.stage());
        self.open_pr.opening = Some(opening);
    }

    /// Looks for the repository `reference` names: the open one, then the ones opened
    /// before. The remotes are read on a thread; a state that waits for its answers has the
    /// outcome when this returns.
    pub(crate) fn find_repository_for(&mut self, reference: PullRequestRef) {
        let mut known: Vec<PathBuf> = Vec::new();
        if let Some(ws) = &self.workspace {
            known.push(ws.git.workdir().to_path_buf());
        }
        for recent in self.recent_repositories() {
            if !known.contains(&recent.path) {
                known.push(recent.path.clone());
            }
        }
        let search = RepositorySearch::start(
            reference.clone(),
            known,
            &self.app_config,
            self.repository.waker(),
        );
        if self.background.waits() {
            let found = search.wait();
            self.finish_repository_search(reference, found);
        } else {
            self.open_pr.searching = Some(reference.to_string());
            self.open_pr.search = Some(search);
        }
    }

    /// The search is over: the pull request is fetched in the open repository, the
    /// repository that has it is opened first, or the prompt says that none has it.
    fn finish_repository_search(&mut self, reference: PullRequestRef, found: Option<PathBuf>) {
        self.open_pr.searching = None;
        match found {
            Some(path) => self.open_repository_for(path, reference),
            None => {
                self.queue_clone_not_found(&reference);
                self.open_pr.error = Some(unknown_repository_message(&reference));
                self.open_pr.unmatched = Some(reference);
            }
        }
    }

    /// "Choose its folder…": the folder picker, for the clone to open the pull request in.
    pub fn choose_folder_for_pull_request(&mut self) {
        if let Some(reference) = self.open_pr.unmatched.clone() {
            self.choose_repository_for(reference);
        }
    }

    /// Makes the repository at `pick` of the ones opened before the one a number is opened
    /// in.
    pub fn pick_pull_request_repository(&mut self, path: &std::path::Path) {
        if let Some(at) = self
            .recent_repositories()
            .iter()
            .position(|r| r.path == path)
        {
            self.open_pr.pick = at;
        }
    }

    /// The step the fetch on its way is at.
    #[cfg(test)]
    pub(crate) fn open_pr_stage(&self) -> Option<OpenStage> {
        self.open_pr.opening.as_ref().map(PullRequestOpening::stage)
    }

    /// The worker stopped: a fetched pull request that waited for it to switch the review
    /// will not be switched to, so the prompt stops saying it is being opened. A fetch still
    /// on its own thread is not the worker's and goes on.
    pub(crate) fn pull_request_switch_stopped(&mut self) {
        if self.open_pr.opening.is_none() && self.open_pr.fetching.take().is_some() {
            self.open_pr.opened_in = None;
            self.queue_opening_ended();
        }
    }

    /// `Esc`, Cancel, or a click outside: closes the prompt and stops a fetch in progress.
    /// A pull request that is already fetched and being switched to is not stopped.
    pub fn close_open_pull_request(&mut self) {
        if self.open_pr.fetching.take().is_some() && !self.is_switching_to_pull_request() {
            // Dropping the fetch cancels it.
            self.open_pr.opening = None;
            self.open_pr.shown_stage = None;
            self.item_stays();
            self.status_message = Some("Stopped fetching the pull request.".to_string());
        }
        if self.open_pr.search.take().is_some() {
            self.open_pr.searching = None;
            self.status_message =
                Some("Stopped looking for the pull request's repository.".to_string());
        }
        self.open_pr.open = false;
        self.open_pr.error = None;
        self.open_pr.unmatched = None;
        // A pull request already fetched was recorded when it was; anything else stopped.
        self.queue_opening_ended();
    }

    /// Picks up the outcome of the background search and of the background fetch. Returns
    /// whether anything changed.
    pub fn poll_open_pull_request(&mut self) -> bool {
        if self.quit_awaits_answer() {
            return false;
        }
        if let Some(found) = self.open_pr.search.as_ref().and_then(|s| s.poll()) {
            if let Some(search) = self.open_pr.search.take() {
                self.finish_repository_search(search.reference().clone(), found);
            }
            return true;
        }
        let Some(outcome) = self.open_pr.opening.as_ref().and_then(|o| o.poll()) else {
            // The indicator names the step the fetch is at: a new step is a new frame.
            let stage = self.open_pr.opening.as_ref().map(PullRequestOpening::stage);
            let changed = stage != self.open_pr.shown_stage;
            self.open_pr.shown_stage = stage;
            return changed;
        };
        self.open_pr.shown_stage = None;
        self.open_pr.opening = None;
        self.finish_open_pull_request(outcome.map_err(|e| e.to_string()));
        true
    }

    /// The reviewer kept the text of the review on screen instead of going to the pull request
    /// that was fetched. It stays fetched; the prompt closes.
    pub(crate) fn fetched_pull_request_dropped(&mut self) {
        if self.open_pr.fetching.is_some() && self.open_pr.opening.is_none() {
            self.item_stays();
            self.open_pr = Default::default();
            self.status_message = Some("The pull request was fetched but not opened.".to_string());
        }
    }

    /// Applies the outcome of a fetch: the review switches to the pull request, or the prompt
    /// stays open with what went wrong, ready for another try.
    ///
    /// The switch is resolved by the worker. Until it has answered the prompt keeps saying
    /// that the pull request is being fetched, so `Enter` does not start another one; then it
    /// closes, or shows why the fetched pull request could not be opened.
    pub fn finish_open_pull_request(&mut self, outcome: Result<OpenedPullRequest, String>) {
        match outcome {
            Ok(opened) => {
                self.queue_pull_request_fetched(&opened.key);
                let mut notice = opened.summary();
                // A repository that was opened for it is named: the reviewer did not pick it.
                if let Some(repository) = self.open_pr.opened_in.take() {
                    notice.push_str(&format!(" · opened in {repository}"));
                }
                self.request_pull_request_switch(opened.target, notice);
            }
            Err(message) => {
                self.queue_opening_ended();
                self.item_stays();
                self.open_pr.fetching = None;
                self.open_pr.opened_in = None;
                if self.open_pr.open {
                    self.open_pr.error = Some(message);
                } else {
                    self.status_message = Some(message);
                }
            }
        }
    }
}

/// Mounts the prompt when it is open.
pub fn mount_open_pull_request(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    if !s.open_pr.open {
        return;
    }
    let fetching = s.open_pr.fetching.as_deref();
    let searching = s.open_pr.searching.as_deref();
    let busy = fetching.is_some() || searching.is_some();

    let scrim = crate::dialog_ui::scrim("open-pr-scrim", theme);

    let mut dialog = col()
        .key("open-pr-dialog")
        .role("dialog")
        .label("Open pull request")
        .w(560.0)
        .radius(9.0)
        .padding(14.0)
        .gap(10.0)
        .fill(theme.bg)
        .border(
            1.0,
            if s.open_pr.error.is_some() {
                theme.crit
            } else {
                theme.border
            },
        )
        // One `Esc` closes the prompt from its field, which would otherwise only lose the focus.
        .on_key_preview(|st: &mut AppState, e: &KeyEvent, _: &mut Tx| open_pull_request_key(st, e))
        .child(
            text("Open Pull Request")
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(
            text(
                "Review a pull request without checking it out. Your working tree, branches \
                 and HEAD stay exactly as they are.",
            )
            .wrap()
            .font(theme.small(kit))
            .color(theme.muted),
        );

    dialog = match (fetching, searching) {
        (Some(reference), _) => dialog.child(
            col()
                .key("open-pr-fetching")
                .w_full()
                .gap(4.0)
                .child(
                    text(match &s.open_pr.opened_in {
                        Some(repository) => {
                            format!("Fetching pull request {reference} in {repository}…")
                        }
                        None => format!("Fetching pull request {reference}…"),
                    })
                    .wrap()
                    .font(theme.ui_semibold(kit))
                    .color(theme.accent),
                )
                .children(s.opening_activity().map(|activity| {
                    crate::activity_ui::indicator(
                        crate::activity_ui::OPEN_PR_ACTIVITY_KEY,
                        &activity,
                        0,
                        theme,
                        kit,
                    )
                })),
        ),
        (None, Some(reference)) => dialog.child(
            col()
                .key("open-pr-searching")
                .w_full()
                .gap(4.0)
                .child(
                    text(format!("Looking for the repository of {reference}…"))
                        .wrap()
                        .font(theme.ui_semibold(kit))
                        .color(theme.accent),
                )
                .child(
                    text("Reading the Git remotes of the repositories opened before.")
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
        ),
        (None, None) => {
            let input = TextInput::new(&s.open_pr.input)
                .label("Pull request")
                .placeholder("123, owner/repo#123, or https://github.com/owner/repo/pull/123")
                .width(None)
                .on_edit(|st: &mut AppState| &mut st.open_pr.input)
                // A suggestion chosen for what was typed before is not one for what is typed.
                .on_change(|st: &mut AppState, _| st.open_pr.suggestion = None)
                .on_submit(|st: &mut AppState, _| st.submit_open_pull_request())
                .build(kit);
            let mut dialog = dialog.child(col().key(OPEN_PR_INPUT_KEY).w_full().child(input));
            if let Some(suggestions) = crate::review_queue_ui::render_suggestions(s, theme, kit) {
                dialog = dialog.child(suggestions);
            }
            if s.workspace.is_none() {
                dialog = dialog.child(number_repositories(s, theme, kit));
            }
            dialog
        }
    };

    if let Some(error) = &s.open_pr.error {
        dialog = dialog.child(
            text(error.clone())
                .key("open-pr-error")
                .wrap()
                .font(theme.small(kit))
                .color(theme.crit),
        );
    }

    let mut buttons = row().w_full().gap(8.0).child(el().grow(1.0)).child(
        row()
            .key("open-pr-cancel")
            .px(10.0)
            .py(5.0)
            .radius(5.0)
            .fill(theme.panel)
            .on_press(|st: &mut AppState| st.close_open_pull_request())
            .child(
                text(if busy { "Stop" } else { "Cancel" })
                    .font(theme.small(kit))
                    .color(theme.muted),
            ),
    );
    if !busy && s.open_pr.unmatched.is_some() {
        buttons = buttons.child(
            row()
                .key(OPEN_PR_CHOOSE_FOLDER_KEY)
                .role("button")
                .label("Choose the folder of its clone")
                .px(10.0)
                .py(5.0)
                .radius(5.0)
                .fill(theme.panel)
                .border(1.0, theme.accent)
                .on_press(|st: &mut AppState| st.choose_folder_for_pull_request())
                .child(
                    text("Choose its folder…")
                        .font(theme.small(kit))
                        .color(theme.accent),
                ),
        );
    }
    if !busy {
        buttons = buttons.child(
            row()
                .key("open-pr-confirm")
                .px(12.0)
                .py(5.0)
                .radius(5.0)
                .fill(theme.accent)
                .on_press(|st: &mut AppState| st.submit_open_pull_request())
                .child(text("Open").font(theme.small(kit)).color(theme.on_accent)),
        );
    }
    dialog = dialog.child(buttons);

    let layer = col()
        .key("open-pr-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(88.0)
        .items_center()
        .child(crate::dialog_ui::modal(
            dialog,
            "open-pr-dialog",
            AppState::close_open_pull_request,
        ));

    overlays.push(scrim);
    overlays.push(layer);
}

/// While no repository is open: the repositories opened before, one of which a number is
/// opened in. A URL or `owner/repo#123` finds its repository by itself.
fn number_repositories(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let recents = s.recent_repositories();
    let mut list = col().key(OPEN_PR_REPOSITORIES_KEY).w_full().gap(4.0);
    if recents.is_empty() {
        return list.child(
            text(
                "No repository is open. A URL or owner/repo#123 is opened in the clone that \
                 has it as a remote; a number needs a repository to be open.",
            )
            .wrap()
            .font(theme.small(kit))
            .color(theme.muted),
        );
    }
    list = list.child(
        text("A number is opened in (↑ ↓ to choose):")
            .font(theme.small(kit))
            .color(theme.muted),
    );
    let pick = s.open_pr.pick.min(recents.len() - 1);
    for (index, recent) in recents.iter().enumerate() {
        let on = index == pick;
        let path = recent.path.clone();
        let shown = s.config_paths.display(&recent.path);
        list = list.child(
            row()
                .key(format!("open-pr-repository-{index}"))
                .role("button")
                .label(format!("Open the number in {}, {shown}", recent.name()))
                .checked(on)
                .w_full()
                .px(8.0)
                .py(4.0)
                .gap(8.0)
                .radius(5.0)
                .center_y()
                .fill(if on { theme.selected_bg } else { theme.panel })
                .border(
                    1.0,
                    if on {
                        theme.border_focus
                    } else {
                        theme.border_subtle
                    },
                )
                .on_press(move |st: &mut AppState| st.pick_pull_request_repository(&path))
                .child(text(recent.name()).font(theme.small(kit)).color(if on {
                    theme.accent
                } else {
                    theme.ink
                }))
                .child(
                    text(shown)
                        .truncate_middle()
                        .font(theme.mono_small(kit))
                        .color(theme.muted),
                ),
        );
    }
    list
}

/// Keys of the "Open pull request" prompt: `Esc` closes it (or stops what it is busy with),
/// `↑` / `↓` choose a suggestion of the Review Queue and `Enter` opens the one chosen, and
/// while no repository is open and a number is typed they choose the repository the number
/// is opened in. The prompt installs
/// it as its key preview too, so the keys work from the focused field.
pub fn open_pull_request_key(s: &mut AppState, e: &KeyEvent) -> bool {
    let typed_number = s
        .open_pr
        .input
        .text
        .parse::<PullRequestRef>()
        .is_ok_and(|reference| reference.repo.is_none());
    let suggestions = s.suggestion_count();
    match e.key {
        Key::Escape => s.close_open_pull_request(),
        // A chosen suggestion opens from wherever the keyboard is.
        Key::Enter if s.open_pr.suggestion.is_some() && !s.open_pull_request_is_busy() => {
            s.submit_open_pull_request();
        }
        Key::Up | Key::Down
            if suggestions > 0
                && !s.open_pull_request_is_busy()
                && !(typed_number && s.workspace.is_none()) =>
        {
            s.open_pr.suggestion = match (e.key == Key::Down, s.open_pr.suggestion) {
                (true, None) => Some(0),
                (true, Some(at)) => Some((at + 1).min(suggestions - 1)),
                (false, Some(0) | None) => None,
                (false, Some(at)) => Some(at - 1),
            };
        }
        Key::Up | Key::Down
            if s.workspace.is_none()
                && !s.open_pull_request_is_busy()
                && !s.recent_repositories().is_empty() =>
        {
            let last = s.recent_repositories().len() - 1;
            let pick = s.open_pr.pick.min(last);
            s.open_pr.pick = if e.key == Key::Down {
                (pick + 1).min(last)
            } else {
                pick.saturating_sub(1)
            };
        }
        _ => return false,
    }
    true
}

/// What the status bar and the prompt call a repository that was opened for a pull request.
pub(crate) fn repository_label(s: &AppState, path: &std::path::Path) -> String {
    format!(
        "{} ({})",
        repository_name(path),
        s.config_paths.display(path)
    )
}
