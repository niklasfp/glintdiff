//! The Worktree Switcher of the desktop app: the main and linked worktrees of the repository,
//! the badge in the toolbar that opens it, and what a row does.
//!
//! Switching is an ordinary repository switch ([`AppState::open_worktree_repository`], the
//! exact-folder probe): it runs off the UI thread, asks before unsaved text is given up, and
//! drops the review it leaves, with its worker, watcher and assistant turn. Comparing reads
//! the other worktree's branch as a `DiffTarget::Range` from the object database: no checkout
//! is touched, and the review is a session of its own.
//!
//! Discovery is in `glintdiff_core::refs` and comes from the worker; nothing here reads Git.

use std::borrow::Cow;
use std::process::{Command, Stdio};

use glintdiff_core::refs::WorktreeInfo;
use rune::{El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, text};
use rune_kit::Kit;

use crate::AppState;
use crate::theme::GuiTheme;
use crate::worker::WorkerReq;

/// Rune key of the Worktree Switcher's card. It takes the keyboard while it is open.
pub const WORKTREE_DIALOG_KEY: &str = "worktree-dialog";
/// Rune key of the scrim that closes the card.
pub const WORKTREE_SCRIM_KEY: &str = "worktree-scrim";
/// How many rows of the switcher.s list are shown at once: the rows themselves are built by
/// index for the part in view.
const WORKTREE_VISIBLE_ROWS: usize = 8;

/// One row: two lines (the name and branch, then the review) with the card.s padding and gap,
/// so it fits its content at any interface and code font size.
fn worktree_row_height(theme: &GuiTheme) -> f32 {
    theme.fonts.ui.line_height + theme.fonts.small.line_height + 10.0
}

/// Rune key of the row with `row_key` in the switcher.s list (a worktree.s `key()`). A row
/// is named by the worktree, never by its place: a listing that moves rows must not move a
/// key with it, and a linked worktree named `main` stays apart from the main worktree.
pub fn worktree_row_key(row_key: &str) -> String {
    format!("worktree-row-{row_key}")
}

/// Whether the Worktree Switcher is open and which row its cursor rests on. Part of the
/// state that belongs to the review on screen, so a switch starts over with it.
#[derive(Clone, Debug, Default)]
pub struct WorktreeUi {
    pub open: bool,
    /// Index into [`AppState::worktrees`].
    pub selected: usize,
}

impl AppState {
    /// The worktree the window has open, once the worker has listed them.
    pub fn current_worktree(&self) -> Option<&WorktreeInfo> {
        self.worktrees.iter().find(|worktree| worktree.is_current)
    }

    /// The worktree the cursor of the switcher rests on.
    pub fn selected_worktree(&self) -> Option<&WorktreeInfo> {
        self.worktrees.get(self.worktree_ui.selected)
    }

    /// The toolbar badge, shown when the repository has linked worktrees besides the one
    /// open: `wt:<name of this worktree>`.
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

    /// Shows the Worktree Switcher, listing the worktrees again first: one added since the
    /// last listing is in it, and one removed is gone.
    pub fn open_worktree_switcher(&mut self) {
        if self.workspace.is_none() {
            return;
        }
        self.palette_open = false;
        self.request_worktrees();
        self.worktree_ui.selected = self
            .worktrees
            .iter()
            .position(|worktree| worktree.is_current)
            .unwrap_or(0);
        self.worktree_ui.open = true;
        self.pending_focus = Some(WORKTREE_DIALOG_KEY);
    }

    pub fn close_worktree_switcher(&mut self) {
        self.worktree_ui.open = false;
    }

    /// Moves the cursor of the switcher by `delta`, without leaving the list.
    pub fn move_worktree_cursor(&mut self, delta: isize) {
        if self.worktrees.is_empty() {
            return;
        }
        let last = self.worktrees.len() - 1;
        let next = self.worktree_ui.selected as isize + delta;
        self.worktree_ui.selected = next.clamp(0, last as isize) as usize;
    }

    /// Opens the worktree under the cursor in place of this one. The switch asks before
    /// unsaved text is given up, as any other repository switch does.
    pub fn switch_selected_worktree(&mut self) {
        let Some(worktree) = self.selected_worktree().cloned() else {
            return;
        };
        if worktree.is_current {
            self.status_message = Some(format!("{} is the worktree already open.", worktree.name));
            return;
        }
        if worktree.is_prunable {
            self.status_message = Some(format!(
                "{} is gone or its registration points nowhere: Git would prune it, so it \
                 cannot be opened.",
                worktree.name
            ));
            return;
        }
        let Some(path) = worktree.path else {
            self.status_message = Some(format!("{} has no working tree to open.", worktree.name));
            return;
        };
        self.worktree_ui.open = false;
        self.open_worktree_repository(path);
    }

    /// Compares the branch of the worktree under the cursor with this review's base, read from
    /// the object database: nothing is checked out. The review is a session of its own, named
    /// by `glintdiff_core::refs`, never the one the branch's checked-out review uses.
    pub fn compare_selected_worktree(&mut self) {
        let Some(worktree) = self.selected_worktree().cloned() else {
            return;
        };
        if worktree.is_current {
            self.status_message =
                Some("Pick another worktree to compare with this one.".to_string());
            return;
        }
        let Some(workspace) = &self.workspace else {
            return;
        };
        let base = if self.config.target.is_checked_out() {
            workspace.context.base_ref.clone()
        } else {
            workspace
                .context
                .base_oid
                .clone()
                .unwrap_or_else(|| workspace.context.base_ref.clone())
        };
        let Some(target) = glintdiff_core::refs::comparison_target(&base, &worktree) else {
            self.status_message = Some(format!("{} has no commit to compare.", worktree.name));
            return;
        };
        self.status_message = Some(format!("Comparing {} with {base}.", worktree.head_label()));
        self.request_target_switch(target);
    }

    /// Copies the working tree path of the worktree under the cursor.
    pub fn copy_selected_worktree_path(&mut self, tx: &mut Tx) {
        let Some(worktree) = self.selected_worktree() else {
            return;
        };
        match &worktree.path {
            Some(path) => {
                tx.copy(path.display().to_string());
                self.status_message = Some(format!("Copied {}.", path.display()));
            }
            None => {
                self.status_message = Some(format!(
                    "{} has no working tree path to copy.",
                    worktree.name
                ));
            }
        }
    }

    /// Opens the worktree under the cursor as a folder in `$VISUAL` / `$EDITOR`.
    pub fn open_selected_worktree_in_editor(&mut self) {
        let Some(path) = self
            .selected_worktree()
            .and_then(|worktree| worktree.path.clone())
        else {
            return;
        };
        let (cmd, args) = self.app_config.gui_editor_folder_command(&path);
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

    /// Applies a listing from the worker, unless a newer one was asked for. The cursor stays
    /// on the worktree it was on, by id; only a listing without it falls back to the current
    /// worktree.
    pub(crate) fn apply_worktrees(
        &mut self,
        seq: u64,
        worktrees: Vec<WorktreeInfo>,
        error: Option<String>,
    ) {
        if seq < self.worktrees_seq {
            return;
        }
        let keep = self
            .worktrees
            .get(self.worktree_ui.selected)
            .map(|worktree| worktree.key());
        self.worktrees_loading = false;
        self.worktrees = worktrees;
        self.worktrees_error = error;
        self.branch_rows_changed();
        if self.worktree_ui.open {
            self.worktree_ui.selected = keep
                .and_then(|key| {
                    self.worktrees
                        .iter()
                        .position(|worktree| worktree.key() == key)
                })
                .or_else(|| {
                    self.worktrees
                        .iter()
                        .position(|worktree| worktree.is_current)
                })
                .unwrap_or(0);
        }
    }
}

/// The keys of the open Worktree Switcher. It has no text field, but its card keeps the keys
/// while it is open, as the other dialogs do.
pub(crate) fn worktree_key(s: &mut AppState, e: &KeyEvent, tx: &mut Tx) -> bool {
    match &e.key {
        Key::Escape => {
            s.close_worktree_switcher();
            true
        }
        Key::Enter => {
            s.switch_selected_worktree();
            true
        }
        Key::Down => {
            move_cursor(s, 1, tx);
            true
        }
        Key::Up => {
            move_cursor(s, -1, tx);
            true
        }
        Key::Text(t) if !e.mods.cmd && !e.mods.ctrl => match t.as_str() {
            "j" => {
                move_cursor(s, 1, tx);
                true
            }
            "k" => {
                move_cursor(s, -1, tx);
                true
            }
            "c" => {
                s.compare_selected_worktree();
                true
            }
            "y" => {
                s.copy_selected_worktree_path(tx);
                true
            }
            "e" => {
                s.open_selected_worktree_in_editor();
                true
            }
            "q" => {
                s.close_worktree_switcher();
                true
            }
            _ => false,
        },
        _ => false,
    }
}

/// Moves the switcher's cursor and brings its row into view; the rows are built by index.
fn move_cursor(s: &mut AppState, delta: isize, tx: &mut Tx) {
    s.move_worktree_cursor(delta);
    if let Some(key) = s.selected_worktree().map(|worktree| worktree.key()) {
        tx.scroll_into_view(worktree_row_key(&key));
    }
}

/// The Worktree Switcher's scrim and card over the window.
pub(crate) fn mount(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    if !s.worktree_ui.open {
        return;
    }

    let scrim = crate::dialog_ui::scrim(WORKTREE_SCRIM_KEY, theme);

    let base = s
        .workspace
        .as_ref()
        .map(|ws| ws.context.base_ref.clone())
        .unwrap_or_default();
    let heading = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(
            text("Worktree Switcher")
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(el().grow(1.0))
        .child(
            text(format!("base {base}"))
                .font(theme.small(kit))
                .color(theme.muted),
        );
    let visible_rows = s.worktrees.len().clamp(1, WORKTREE_VISIBLE_ROWS) as f32;
    let row_height = worktree_row_height(theme);
    let mut list = col().key("worktree-list").w_full().gap(0.0);
    if s.worktrees.is_empty() {
        let message = if s.worktrees_loading {
            "Reading the worktrees…"
        } else if let Some(error) = &s.worktrees_error {
            error.as_str()
        } else {
            "No worktree is listed."
        };
        list = list.child(
            text(message.to_string())
                .key("worktree-empty")
                .font(theme.small(kit))
                .color(theme.muted),
        );
    } else {
        // Rows are built only for the part of the list in view; a repository can have a
        // worktree per thread there is.
        let row_theme = theme.clone();
        let row_kit = kit.clone();
        let rows = col()
            .key("worktree-rows")
            .w_full()
            .gap(0.0)
            .growth(crate::views::rows_land_at_once())
            .virtual_rows(
                s.worktrees.len(),
                row_height,
                |st: &AppState, index| {
                    st.worktrees
                        .get(index)
                        .map(|worktree| Cow::Owned(worktree_row_key(&worktree.key())))
                        .unwrap_or(Cow::Borrowed(""))
                },
                move |st: &AppState, index| {
                    let selected = index == st.worktree_ui.selected;
                    let Some(worktree) = st.worktrees.get(index) else {
                        return el();
                    };
                    let key = worktree.key();
                    let (details, glance) = worktree_details(worktree);
                    worktree_row(
                        st,
                        &row_theme,
                        &row_kit,
                        worktree,
                        &details,
                        glance.as_deref(),
                        selected,
                    )
                    .on_press(move |st: &mut AppState| {
                        if st
                            .selected_worktree()
                            .is_some_and(|worktree| worktree.key() == key)
                        {
                            st.switch_selected_worktree();
                        } else if let Some(index) = st
                            .worktrees
                            .iter()
                            .position(|worktree| worktree.key() == key)
                        {
                            st.worktree_ui.selected = index;
                        }
                    })
                },
            )
            .virtual_rows_version((s.worktrees_seq, s.worktree_ui.selected, s.worktrees.len()));
        list = list.child(
            kit.scroll_bar(
                col()
                    .key("worktree-scroll")
                    .w_full()
                    .h(row_height * visible_rows)
                    .clip_rounded(5.0)
                    .scroll(ScrollSpec::default())
                    .child(rows),
            ),
        );
    }

    let hints = row()
        .w_full()
        .gap(6.0)
        .child(
            text("Enter switch · c compare with base · y copy path · e open in editor · Esc close")
                .font(theme.small(kit))
                .color(theme.muted),
        )
        .child(el().grow(1.0))
        .child(
            row()
                .key("worktree-compare-selected")
                .px(10.0)
                .py(4.0)
                .radius(5.0)
                .fill(theme.panel)
                .on_press(|st: &mut AppState| st.compare_selected_worktree())
                .child(text("Compare").font(theme.small(kit)).color(theme.muted)),
        )
        .child(
            row()
                .key("worktree-switch-selected")
                .px(10.0)
                .py(4.0)
                .radius(5.0)
                .fill(theme.accent)
                .on_press(|st: &mut AppState| st.switch_selected_worktree())
                .child(text("Switch").font(theme.small(kit)).color(theme.on_accent)),
        );

    let dialog = col()
        .key(WORKTREE_DIALOG_KEY)
        .role("dialog")
        .label("Worktree Switcher")
        .w(720.0)
        .radius(9.0)
        .padding(14.0)
        .gap(10.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .on_key_preview(|st: &mut AppState, e: &KeyEvent, tx: &mut Tx| worktree_key(st, e, tx))
        .child(heading)
        .child(list)
        .child(hints);

    let layer = col()
        .key("worktree-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(96.0)
        .items_center()
        .child(crate::dialog_ui::modal(
            dialog,
            WORKTREE_DIALOG_KEY,
            AppState::close_worktree_switcher,
        ));

    overlays.push(scrim);
    overlays.push(layer);
}

/// The statuses of one worktree: current, locked, prunable, and separately its branch review.
fn worktree_details(worktree: &WorktreeInfo) -> (Vec<String>, Option<String>) {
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
    if worktree.is_prunable {
        details.push("prunable".to_string());
    }
    let glance = worktree.glance.as_ref().and_then(|glance| glance.line());
    (details, glance)
}

fn worktree_row(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    worktree: &WorktreeInfo,
    details: &[String],
    glance: Option<&str>,
    selected: bool,
) -> El {
    // The selected row is marked by a bar at its left rather than by a fill: an issue key is a
    // link in the accent colour, which stays readable on the card's own background. Every row
    // is two lines tall, so the list's fixed row height has no blank band.
    let name = if worktree.is_current {
        format!("● {}", worktree.name)
    } else {
        format!("  {}", worktree.name)
    };
    let mut card = col()
        .w_full()
        .px(8.0)
        .py(4.0)
        .gap(2.0)
        .radius(5.0)
        .fill(theme.panel)
        .cursor(rune::Cursor::Pointer);
    if selected {
        card = card.border_sides([0.0, 0.0, 0.0, 2.0], theme.accent);
    }
    // Real column widths let the layout keep the issue keys their room first: the name and
    // branch truncate with an ellipsis, and what is left of the line goes to the status and
    // then to the keys at the right end.
    let mut line = row()
        .w_full()
        .gap(8.0)
        .child(
            text(name)
                .w(180.0)
                .truncate()
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(
            text(worktree.head_label())
                .w(210.0)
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
    card.child(line).child(
        text(glance.unwrap_or("no review yet").to_string())
            .key(format!("worktree-glance-{}", worktree.key()))
            .truncate()
            .font(theme.small(kit))
            .color(theme.muted),
    )
}
