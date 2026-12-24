//! The worktrees of the repository: which one is open, the badge that names it, and what the
//! switcher (`switcher_ui`) can do with one.
//!
//! Switching is an ordinary repository switch ([`AppState::open_worktree_repository`], the
//! exact-folder probe): it runs off the UI thread, asks before unsaved text is given up, and
//! drops the review it leaves, with its worker, watcher and assistant turn. Comparing reads
//! the other worktree's branch as a `DiffTarget::Range` from the object database: no checkout
//! is touched, and the review is a session of its own.
//!
//! Discovery is in `glintdiff_core::refs` and comes from the worker; nothing here reads Git.

use std::process::{Command, Stdio};

use glintdiff_core::git::DiffTarget;
use glintdiff_core::refs::WorktreeInfo;
use glintdiff_core::store::ReviewGlance;
use rune::{El, Tx, col, el, icon, row, text};
use rune_kit::Kit;

use crate::AppState;
use crate::frame_ui::BRANCH_ICON;
use crate::theme::GuiTheme;
use crate::worker::WorkerReq;

/// Rune key of the row with `row_key` in the switcher (a worktree's `key()`). A row is named by
/// the worktree, never by its place: a listing that moves rows must not move a key with it, and
/// a linked worktree named `main` stays apart from the main worktree.
pub fn worktree_row_key(row_key: &str) -> String {
    format!("worktree-row-{row_key}")
}

impl AppState {
    /// The worktree the window has open, once the worker has listed them.
    pub fn current_worktree(&self) -> Option<&WorktreeInfo> {
        self.worktrees.iter().find(|worktree| worktree.is_current)
    }

    fn worktree(&self, key: &str) -> Option<WorktreeInfo> {
        self.worktrees.iter().find(|w| w.key() == key).cloned()
    }

    /// What the name in the title bar ends with when the repository has linked worktrees
    /// besides the one open: `wt:<name of this worktree>`.
    pub fn worktree_badge(&self) -> Option<String> {
        if self.worktrees.len() < 2 {
            return None;
        }
        let current = self.current_worktree()?;
        Some(format!("wt:{}", current.name))
    }

    /// Asks the worker for the worktrees; the answer is applied in `poll_state`.
    pub(crate) fn request_worktrees(&mut self) {
        self.worktrees_seq += 1;
        self.worktrees_loading = true;
        self.worktrees_error = None;
        let seq = self.worktrees_seq;
        self.send_worker(WorkerReq::ListWorktrees { seq });
    }

    /// Shows the work checked out in the worktree `key`: its item when it is open already, else
    /// its repository in place of this one. A switch asks before unsaved text is given up, as
    /// any other does; the switcher stays open with the reason when there is nothing to show.
    pub fn switch_to_worktree(&mut self, key: &str) {
        let Some(worktree) = self.worktree(key) else {
            return;
        };
        let name = &worktree.name;
        let refusal = if worktree.is_current
            && self.config.target.is_checked_out()
            && !self.covers_review()
        {
            Some(format!("{name} is the worktree already open."))
        } else if worktree.is_prunable {
            Some(format!(
                "{name} is gone or its registration points nowhere: Git would prune it, so it \
                 cannot be opened."
            ))
        } else if worktree.is_missing {
            Some(format!(
                "The folder of {name} is not there, so it cannot be opened."
            ))
        } else if worktree.path.is_none() {
            Some(format!("{name} has no working tree to open."))
        } else {
            None
        };
        if let Some(why) = refusal {
            self.refuse_in_switcher(why);
            return;
        }
        let Some(path) = worktree.path else { return };
        self.close_open_pull_request();
        if let Some(item) = self.open_items.of_worktree(&path) {
            self.switch_to_item(item);
        } else if worktree.is_current {
            // A pull request or a comparison read from this repository is on screen.
            self.request_target_switch(DiffTarget::BranchAndWorkingTree);
        } else {
            self.open_worktree_repository(path);
        }
    }

    /// Compares the branch of the worktree `key` with this review's base, read from the object
    /// database: nothing is checked out. The review is a session of its own, named by
    /// `glintdiff_core::refs`, never the one the branch's checked-out review uses.
    pub fn compare_worktree(&mut self, key: &str) {
        let Some(worktree) = self.worktree(key) else {
            return;
        };
        if worktree.is_current {
            self.refuse_in_switcher("Pick another worktree to compare with this one.".into());
            return;
        }
        let base = self.review_base();
        let Some(target) = glintdiff_core::refs::comparison_target(&base, &worktree) else {
            self.refuse_in_switcher(format!("{} has no commit to compare.", worktree.name));
            return;
        };
        self.close_open_pull_request();
        let notice = format!("Comparing {} with {base}.", worktree.head_label());
        self.compare_in_review(target, notice);
    }

    /// Copies the working tree path of the worktree `key`.
    pub fn copy_worktree_path(&mut self, key: &str, tx: &mut Tx) {
        let Some(worktree) = self.worktree(key) else {
            return;
        };
        self.status_message = Some(match &worktree.path {
            Some(path) => {
                tx.copy(path.display().to_string());
                format!("Copied {}.", path.display())
            }
            None => format!("{} has no working tree path to copy.", worktree.name),
        });
    }

    /// Opens the worktree `key` as a folder in `$VISUAL` / `$EDITOR`.
    pub fn open_worktree_in_editor(&mut self, key: &str) {
        let Some(path) = self.worktree(key).and_then(|worktree| worktree.path) else {
            return;
        };
        self.open_folder_in_editor(&path);
    }

    /// Opens a folder in the reviewer's editor.
    pub(crate) fn open_folder_in_editor(&mut self, path: &std::path::Path) {
        let (cmd, args) = self.app_config.gui_editor_folder_command(path);
        match Command::new(&cmd)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => self.status_message = Some(format!("Opened {} in {cmd}.", path.display())),
            Err(e) => self.status_message = Some(format!("Failed to launch {cmd}: {e}")),
        }
    }

    /// Applies a listing from the worker, unless a newer one was asked for.
    pub(crate) fn apply_worktrees(
        &mut self,
        seq: u64,
        worktrees: Vec<WorktreeInfo>,
        error: Option<String>,
    ) {
        if seq < self.worktrees_seq {
            return;
        }
        self.worktrees_loading = false;
        self.worktrees = worktrees;
        self.worktrees_error = error;
        self.branches.version += 1;
    }
}

impl AppState {
    /// The line about the review of a worktree's branch, on Home and in the switcher: what is
    /// stored of it, and how far it has come where it is open.
    pub(crate) fn worktree_review_line(&self, worktree: &WorktreeInfo) -> Option<String> {
        let open = self.worktree_files_done(worktree);
        match &worktree.glance {
            Some(glance) => glance.line_with(open),
            None => ReviewGlance::default().line_with(open),
        }
    }
}

/// The statuses of one worktree: current, locked, missing and prunable.
pub(crate) fn worktree_details(worktree: &WorktreeInfo) -> Vec<String> {
    let mut details = Vec::new();
    if worktree.is_current {
        details.push("current".to_string());
    }
    if worktree.is_locked {
        let reason = worktree
            .lock_reason
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty());
        details.push(match reason {
            Some(reason) => format!("locked: {}", reason.lines().collect::<Vec<_>>().join(" ")),
            None => "locked".to_string(),
        });
    }
    if worktree.is_missing {
        details.push("missing".to_string());
    }
    if worktree.is_prunable {
        details.push("prunable".to_string());
    }
    details
}

/// What the switcher shows of a worktree: its name, branch, statuses and issue keys, and its
/// branch's review on the line below, after the `age` of its last commit. `end` is what stands at
/// its right end.
pub(crate) fn worktree_row(
    s: &AppState,
    worktree: &WorktreeInfo,
    age: Option<String>,
    end: El,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let details = worktree_details(worktree);
    let review = s.worktree_review_line(worktree);
    let below = [
        age,
        Some(review.unwrap_or_else(|| "no review yet".to_string())),
    ];
    let below: Vec<String> = below.into_iter().flatten().collect();
    // Real column widths let the layout keep the issue keys their room first: the name and
    // branch truncate with an ellipsis, and what is left of the line goes to the status and
    // then to the keys at the right end.
    let mut line = row()
        .w_full()
        .gap(8.0)
        .child(
            text(worktree.name.clone())
                .w(150.0)
                .truncate()
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(
            text(worktree.head_label())
                .w(190.0)
                .truncate()
                .font(theme.mono_small(kit))
                .color(theme.ink_secondary),
        );
    if !details.is_empty() {
        line = line.child(
            text(details.join(" · "))
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .font(theme.small(kit))
                .color(theme.muted),
        );
    } else {
        line = line.child(el().grow(1.0));
    }
    for key in &worktree.issue_keys {
        let url = s.external.links.resolve_key(key).url;
        // A key with no known address is plain text: it takes the row's colour, where a link
        // carries its own.
        line = line.child(
            crate::links_ui::link_label(key.clone(), url.as_deref(), theme)
                .key(format!("worktree-key-{}-{}", worktree.key(), key))
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        );
    }
    let lines = col().grow(1.0).min_w(0.0).gap(2.0).child(line).child(
        text(below.join(" · "))
            .key(format!("worktree-glance-{}", worktree.key()))
            .truncate()
            .font(theme.small(kit))
            .color(theme.muted),
    );
    row()
        .gap(8.0)
        .center_y()
        .child(
            icon(&BRANCH_ICON, 16.0)
                .color(theme.ink_secondary)
                .a11y_hidden(),
        )
        .child(lines)
        .child(end)
}
