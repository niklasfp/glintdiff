//! What the main pane shows, and which pane has the keyboard, after tabs were left and Home came
//! and went while something was on its way: the text, the comments, the mark and the diff of the
//! file, not only where in it the reader is.

use super::*;

/// What is wrong with the file in the pane once nothing is on its way: another text than the
/// file's, comments that are not in it, another mark than the list's, or a diff that is not what
/// the options say. A text that is behind is right when the banner says so.
pub(super) fn fault_in_pane(s: &AppState) -> Option<String> {
    if !s.tab_shows_file() || !s.changes_are_listed() {
        return None;
    }
    let tab = s.tab();
    let in_view = match tab {
        WindowTab::Changes => MainViewMode::Diff,
        _ => MainViewMode::Source,
    };
    let Some(path) = s.shown_path() else {
        // Code is empty until a file was opened there or Changes had one to hand over.
        let of_commit = s.history.inspector.as_ref();
        let has_one = match tab {
            WindowTab::Changes => !s.entries.is_empty(),
            WindowTab::History => of_commit.is_some_and(|c| !c.detail.files.is_empty()),
            _ => false,
        };
        return has_one.then(|| format!("{tab:?} shows no file"));
    };
    if tab == WindowTab::History {
        return fault_in_commit(s, path);
    }
    let is_diff = s.main_view_mode == MainViewMode::Diff;
    if s.is_read_only_browse() && !s.entries.is_empty() {
        return Some("the files at a commit have changes".to_string());
    }
    if tab == WindowTab::Code && is_diff && !s.is_change(path) {
        return Some(format!("{path} is a diff in Code and no change"));
    }
    let ws = s.workspace.as_ref()?;
    let entry = s.entries.iter().find(|entry| entry.stat.path == path);
    if tab == WindowTab::Changes && entry.is_some() && s.main_view_mode != in_view {
        return Some(format!("{path} is a source in Changes"));
    }
    let browsed = s.browse_ref().map(|browse| browse.rev.clone());
    let of_commit = s.source_rev.clone().or(browsed);
    if s.config.target.includes_working_tree() && of_commit.is_none() && !s.dirty_banner {
        let on_disk = std::fs::read_to_string(ws.git.workdir().join(path)).unwrap_or_default();
        let shown = match (s.main_view_mode, &s.focused, &s.source_view) {
            (MainViewMode::Diff, Some(diff), _) => {
                String::from_utf8_lossy(diff.blobs.new_bytes.as_deref().unwrap_or_default())
                    .into_owned()
            }
            (_, _, Some(source)) => source.blob.text.clone(),
            _ => String::new(),
        };
        if shown != on_disk {
            return Some(format!("{path} is old on {tab:?} and nothing says so"));
        }
    }
    if let (Some(rev), Some(source)) = (&of_commit, &s.source_view)
        && git_text(ws.git.workdir(), &format!("{rev}:{path}")) != source.blob.text
    {
        return Some(format!("{path} is not the one of {rev}"));
    }
    let entry = entry?;
    if let Some(change) = s.shown_change()
        && change.status != entry.status
    {
        let (pane, list) = (change.status, entry.status);
        return Some(format!(
            "{path} is {pane:?} in the pane, {list:?} in the list"
        ));
    }
    if s.main_view_mode == MainViewMode::Diff {
        let focused = s.focused.as_ref()?;
        let stored = s.all_comments.iter();
        let stored = stored.filter(|c| c.path.as_deref() == Some(path)).count();
        if focused.comments.len() != stored {
            let shown = focused.comments.len();
            return Some(format!("{path} has {shown} comments of {stored}"));
        }
        if !s.dirty_banner {
            let fresh = ws.load_focused_file(&entry.stat, &s.diff_opts, false);
            if fresh.expect("the diff").diff != focused.diff {
                return Some(format!("{path} has a diff of other options"));
            }
        }
    }
    None
}

/// The same for the diff of a commit: it is what that commit changed in the file, with nothing
/// of the review on it.
fn fault_in_commit(s: &AppState, path: &str) -> Option<String> {
    let commit = s.history.inspector.as_ref()?;
    let oid = &commit.detail.oid;
    let Some(row) = commit.detail.files.iter().find(|row| row.path == path) else {
        return Some(format!("{path} is no file of {oid}"));
    };
    let Some(focused) = s
        .focused
        .as_ref()
        .filter(|_| s.main_view_mode == MainViewMode::Diff)
    else {
        return Some(format!("{path} is a source in Commits"));
    };
    if s.focused_rev.as_ref() != Some(oid) {
        return Some(format!("{path} is of {:?}, {oid} is open", s.focused_rev));
    }
    if !focused.comments.is_empty() {
        return Some(format!("{path} has comments in Commits"));
    }
    let ws = s.workspace.as_ref()?;
    let fresh = ws.load_commit_file(oid, path, Some(row), &s.diff_opts, false);
    if fresh.expect("the diff").diff != focused.diff {
        return Some(format!("{path} has another diff than {oid}"));
    }
    None
}

/// The text of `object`, a commit and a path.
fn git_text(repo: &Path, object: &str) -> String {
    let out = std::process::Command::new("git")
        .args(["show", object])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "{object}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// What is stored of the review on screen: its comments, and the files that are marked.
fn written(s: &AppState) -> (usize, Vec<String>) {
    let ws = s.workspace.as_ref().unwrap();
    let comments = ws.store.list_comments(ws.session.id, None).unwrap().len();
    let mut marked: Vec<String> = Vec::new();
    for path in [PRICING, PRICING_TEST] {
        let file = ws.store.file_review(ws.session.id, path).unwrap();
        let hunks = ws.store.list_hunk_reviews(ws.session.id, path).unwrap();
        marked.push(format!("{path}: {file:?} {}", hunks.len()));
    }
    (comments, marked)
}

pub(super) fn git(repo: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=a", "-c", "user.email=a@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
}

pub(super) fn edit_on_disk(s: &AppState, path: &str, note: &str) {
    let file = s.workspace.as_ref().unwrap().git.workdir().join(path);
    if let Ok(text) = std::fs::read_to_string(&file) {
        std::fs::write(&file, format!("// {note}\n{text}")).unwrap();
    }
}

/// Stores a comment on the cursor's line, when one can be written there.
fn comment(rt: &mut Runtime<AppState>) -> bool {
    rt.update(|s, tx| s.open_composer_at_cursor(tx));
    rest(rt);
    if !rt.state.composer_open {
        return false;
    }
    rt.update(|s, _| {
        s.composer_body = rune::TextEdit::new("Why this line?".to_string());
        s.submit_composer();
    });
    rest(rt);
    assert!(!rt.state.composer_open, "{:?}", rt.state.status_message);
    true
}

/// Does `act` on the file of each of `tabs`, goes to another tab at each moment before the file
/// is read again, and comes back: the pane then shows what `act` did.
fn shows_after_leaving(
    rt: &mut Runtime<AppState>,
    tabs: &[&str],
    act: impl Fn(&mut Runtime<AppState>),
) {
    let mut faults = Vec::new();
    let others = |tab| {
        ["1", "2", "4", "3"]
            .into_iter()
            .filter(move |by| *by != tab)
    };
    for (tab, by) in tabs
        .iter()
        .flat_map(|tab| others(*tab).map(|by| (*tab, by)))
    {
        for answers in 0..4 {
            text_key(rt, tab);
            deliver(rt);
            act(rt);
            for _ in 0..answers {
                answer(rt);
            }
            text_key(rt, by);
            deliver(rt);
            text_key(rt, tab);
            deliver(rt);
            if let Some(fault) = fault_in_pane(&rt.state) {
                faults.push(format!("{tab} left by {by} after {answers}: {fault}"));
                // The next one starts from what is right.
                text_key(rt, "r");
                deliver(rt);
            }
        }
    }
    assert!(faults.is_empty(), "{faults:#?}");
}

#[test]
fn a_file_that_was_reloaded_shows_its_new_text_after_its_tab_was_left() {
    let (_fx, mut rt, _, _) = two_items();
    shows_after_leaving(&mut rt, &["2", "4"], |rt| {
        let path = rt.state.shown_path().expect("a file").to_string();
        edit_on_disk(&rt.state, &path, "another line");
        text_key(rt, "r");
    });
}

#[test]
fn a_comment_that_was_stored_shows_after_its_tab_was_left() {
    // Comments are not written in Code.
    let (_fx, mut rt, _, _) = two_items();
    shows_after_leaving(&mut rt, &["2"], |rt| {
        assert!(comment(rt), "{:?}", rt.state.status_message);
    });
}

#[test]
fn a_mark_that_was_stored_shows_after_its_tab_was_left() {
    let (_fx, mut rt, _, _) = two_items();
    shows_after_leaving(&mut rt, &["2", "4"], |rt| {
        rt.update(|s, _| s.toggle_focused_file_reviewed());
        rest(rt);
    });
}

#[test]
fn another_diff_option_holds_after_its_tab_was_left() {
    // A long file with one line that only moved and another one far from it that changed.
    let (fx, _linked) = open_work_fixture();
    let lines = |moved: &str, changed: &str| {
        let line = |at| match at {
            5 => format!("{moved}let step_5 = 5;\n"),
            45 => format!("let step_45 = {changed};\n"),
            at => format!("let step_{at} = {at};\n"),
        };
        (0..60).map(line).collect::<String>()
    };
    let file = fx.config.repo_path.join("src/steps.rs");
    std::fs::write(&file, lines("", "45")).unwrap();
    git(&fx.config.repo_path, &["add", "-A"]);
    git(&fx.config.repo_path, &["commit", "-qm", "steps"]);
    std::fs::write(&file, lines("    ", "54")).unwrap();
    let mut config = fx.config.clone();
    config.target = DiffTarget::UncommittedOnly;
    let mut rt = polled_window(with_an_assistant(config));
    settle(&mut rt);
    assert_eq!(rt.state.shown_path(), Some("src/steps.rs"));
    rt.update(|s, _| s.hold_answers());

    let rows = |s: &AppState| s.focused.as_ref().map(|f| f.diff.clone());
    let before = rows(&rt.state);
    rt.update(|s, _| s.toggle_whitespace());
    deliver(&mut rt);
    let less = rows(&rt.state);
    assert_ne!(less, before);
    rt.update(|s, _| s.toggle_full_context());
    deliver(&mut rt);
    assert_ne!(rows(&rt.state), less);

    shows_after_leaving(&mut rt, &["2", "4"], |rt| {
        rt.update(|s, _| s.toggle_whitespace());
        rest(rt);
    });
    shows_after_leaving(&mut rt, &["2"], |rt| {
        rt.update(|s, _| s.toggle_full_context());
        rest(rt);
    });
}

#[test]
fn a_file_that_changed_shows_the_same_text_in_both_tabs() {
    let (_fx, mut rt, _, _) = two_items();
    for tab in ["4", "2"] {
        // Both tabs have shown the file before.
        for key in ["2", "4", tab] {
            text_key(&mut rt, key);
            deliver(&mut rt);
            if rt.state.shown_path() != Some(PRICING) {
                open_match(&mut rt, PRICING, 3);
                deliver(&mut rt);
            }
        }
        edit_on_disk(&rt.state, PRICING, tab);
        text_key(&mut rt, "r");
        deliver(&mut rt);
        assert_eq!(fault_in_pane(&rt.state), None, "reloaded on {tab}");
        text_key(&mut rt, if tab == "2" { "4" } else { "2" });
        deliver(&mut rt);
        assert_eq!(rt.state.shown_path(), Some(PRICING));
        assert_eq!(fault_in_pane(&rt.state), None, "after a reload on {tab}");
    }
}

#[test]
fn a_comment_opened_from_overview_is_in_a_diff_that_was_left_before_it_was_read_again() {
    let (_fx, mut rt, _, _) = two_items();
    text_key(&mut rt, "2");
    deliver(&mut rt);
    assert!(comment(&mut rt));
    text_key(&mut rt, "1");
    deliver(&mut rt);
    let comment = rt.state.all_comments.first().expect("the comment").clone();
    rt.update(move |s, tx| {
        s.navigate_to_comment(comment.path.clone().unwrap(), comment.id, Some(tx));
    });
    deliver(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(fault_in_pane(&rt.state), None);
}

// ----- The keyboard ----------------------------------------------------------------------------

/// The tab, the pane that is to have the keyboard, and what has it.
fn keyboard(rt: &Runtime<AppState>) -> (WindowTab, FocusPane, Option<String>) {
    (rt.state.tab(), rt.state.focused_pane(), focused_key(rt))
}

/// A way back to the tab that is covered, by its name.
type WayBack<'a> = (&'a str, &'a dyn Fn(&mut Runtime<AppState>, WindowTab));

/// Covers each tab, in each of its panes, by `cover`, then goes back by each of `back`.
fn keyboard_is_back_after(cover: &[&str], back: &[WayBack]) {
    let (_fx, mut rt, _, _) = two_items();
    let mut faults = Vec::new();
    for tab in WindowTab::ALL {
        for pane in [FocusPane::Files, FocusPane::Diff, FocusPane::Inspector] {
            for (by, go) in back {
                text_key(&mut rt, tab.digit());
                deliver(&mut rt);
                rt.update(|s, tx| s.focus_pane(pane, tx));
                rest(&mut rt);
                let before = keyboard(&rt);
                for key in cover {
                    text_key(&mut rt, key);
                    deliver(&mut rt);
                }
                assert!(rt.state.covers_review());
                go(&mut rt, tab);
                deliver(&mut rt);
                assert!(!rt.state.covers_review(), "{by}");
                if keyboard(&rt) != before {
                    faults.push(format!("{by}: {before:?}, now {:?}", keyboard(&rt)));
                }
            }
        }
    }
    assert!(faults.is_empty(), "{faults:#?}");
}

#[test]
fn whatever_leads_back_from_home_gives_the_keyboard_back() {
    let escape = |rt: &mut Runtime<AppState>, _: WindowTab| {
        while rt.state.covers_review() {
            press(rt, Key::Escape, plain());
        }
    };
    let item = |rt: &mut Runtime<AppState>, _: WindowTab| item_key(rt, "1");
    let tab = |rt: &mut Runtime<AppState>, tab: WindowTab| {
        rt.update(move |s, tx| s.show_tab(tab, Some(tx)));
        rest(rt);
    };
    let folder = |rt: &mut Runtime<AppState>, _: WindowTab| {
        let open = rt.state.config.repo_path.clone();
        rt.update(move |s, _| s.open_recent(&open));
        rest(rt);
    };
    let back: [WayBack; 4] = [
        ("Esc", &escape),
        ("the item's key", &item),
        ("its tab", &tab),
        ("the folder that is open", &folder),
    ];
    // The view of the queue it was left on, and another place.
    for cover in [&["Q"][..], &["Q", "["]] {
        keyboard_is_back_after(cover, &back);
    }
}

#[test]
fn the_way_back_to_a_review_without_a_file_leaves_the_keyboard_in_a_pane() {
    let (fx, _linked) = open_work_fixture();
    git(&fx.config.repo_path, &["add", "-A"]);
    git(&fx.config.repo_path, &["commit", "-qm", "all"]);
    for hide_list in [false, true] {
        let mut config = fx.config.clone();
        config.target = DiffTarget::UncommittedOnly;
        let mut rt = polled_window(with_an_assistant(config));
        settle(&mut rt);
        assert!(rt.state.entries.is_empty());
        text_key(&mut rt, "3");
        settle(&mut rt);
        open_commit_row(&mut rt, 0);
        if hide_list {
            press(&mut rt, Key::Text("b".into()), command());
            assert!(!rt.state.list_shown());
        }
        rt.update(|s, _| s.hold_answers());
        press(&mut rt, Key::Escape, plain());
        let when = format!("list hidden: {hide_list}");
        assert_eq!(rt.state.tab(), WindowTab::Changes, "{when}");
        keyboard_is_in_its_pane(&rt, &when);
        while answer(&mut rt) {
            keyboard_is_in_its_pane(&rt, &when);
        }
        press(&mut rt, Key::Enter, plain());
        assert!(!rt.state.settings.open, "{when}");
    }
}

// ----- Random sequences ------------------------------------------------------------------------

/// Plays every step a reader can take, also the ones that change what is shown, and looks at
/// the pane and the keyboard after each of them. Where the reader is in a file is checked by
/// [`super::play`], whose steps leave that alone.
struct FreePlay {
    rt: Runtime<AppState>,
    steps: Vec<String>,
    edits: usize,
    /// The titles of items that were taken out of the strip while another one showed.
    closed: Vec<crate::strip_ui::OpenTitle>,
    /// The reader goes to older versions of a file too, and chooses parts of the review.
    versions: bool,
    /// How often a mark or a comment was asked for on an older version or on one commit.
    refused: usize,
}

impl FreePlay {
    fn last(&self) -> String {
        let from = self.steps.len().saturating_sub(16);
        format!(
            "step {}: {}",
            self.steps.len(),
            self.steps[from..].join(" ")
        )
    }

    fn check(&self) {
        let (s, last) = (&self.rt.state, self.last());
        let items = s.open_items.items();
        let back = items.iter().find(|item| self.closed.contains(&item.title));
        assert!(back.is_none(), "a closed item is back, {last}");
        let free = !s.covers_review() && !s.dialog_open();
        if free {
            keyboard_is_in_its_pane(&self.rt, &last);
        }
        if s.is_loading() || s.is_opening_repository() || s.dialog_open() {
            return;
        }
        assert!(s.on_its_way.is_none(), "{:?}, {last}", s.on_its_way);
        if free {
            assert_eq!(fault_in_pane(s), None, "{last}");
        }
    }

    /// Goes on to another file of the open commit, or opens the newest commit from wherever the
    /// reader is.
    fn read_commit(&mut self, dice: &mut Dice) {
        let files = self.rt.state.history.inspector.as_ref();
        let files = files.map_or(Vec::new(), |commit| commit.detail.files.clone());
        let on_commits = self.rt.state.tab() == WindowTab::History;
        if on_commits && !files.is_empty() && dice.roll(2) == 0 {
            let path = files[dice.roll(files.len() as u64) as usize].path.clone();
            self.rt.update(|s, _| s.show_commit_file(&path));
        } else {
            self.rt
                .update(|s, _| s.show_commit("HEAD".to_string(), None));
        }
        rest(&mut self.rt);
    }

    /// Types into a field of the tab while answers arrive.
    fn type_text(&mut self, dice: &mut Dice) {
        let field = match self.rt.state.tab() {
            WindowTab::Overview => return,
            WindowTab::History => crate::history_ui::COMMIT_FILTER_KEY,
            WindowTab::Code => crate::TREE_FILTER_INPUT_KEY,
            WindowTab::Changes => crate::FIND_INPUT_KEY,
        };
        if field == crate::FIND_INPUT_KEY {
            text_key(&mut self.rt, "/");
        }
        if self.rt.find(field).is_none() {
            return;
        }
        if field == crate::history_ui::COMMIT_FILTER_KEY && dice.roll(2) == 0 {
            self.rt
                .update(|s, _| s.show_commit("HEAD".to_string(), None));
            rest(&mut self.rt);
        }
        type_into(&mut self.rt, field);
        text_key(&mut self.rt, "a");
        for _ in 0..=dice.roll(4) {
            let tab = self.rt.state.tab();
            answer(&mut self.rt);
            let s = &self.rt.state;
            if s.dialog_open() || s.tab() != tab || self.rt.find(field).is_none() {
                break;
            }
            assert!(field_has_focus(&self.rt, field), "{field}, {}", self.last());
        }
        if dice.roll(2) == 0 && field_has_focus(&self.rt, field) {
            press(&mut self.rt, Key::Text("k".into()), command());
            for _ in 0..dice.roll(4) {
                answer(&mut self.rt);
                assert!(self.rt.state.palette_open, "{}", self.last());
            }
            press(&mut self.rt, Key::Escape, plain());
            rest(&mut self.rt);
            let shows = self.rt.find(field).is_some() && !self.rt.state.dialog_open();
            assert!(
                !shows || field_has_focus(&self.rt, field),
                "{field} under the palette, {}",
                self.last()
            );
        }
        self.rt.update(|s, tx| {
            s.tree_filter_path.clear();
            s.sync_tree_filter_path();
            s.history.filter.clear();
            s.apply_commit_filter();
            let pane = s.focused_pane();
            s.focus_pane(pane, tx);
        });
        rest(&mut self.rt);
    }

    /// Takes an item out of the strip, and opens the linked worktree again when it is gone.
    fn close_item(&mut self, dice: &mut Dice, linked: &Path) {
        let items = self.rt.state.open_items.items();
        if items.len() > 1 {
            let id = items[dice.roll(items.len() as u64) as usize].id;
            // Half of the time the one that is on its way.
            let asked = self
                .rt
                .state
                .on_its_way
                .as_ref()
                .and_then(|asked| asked.item);
            let id = asked.filter(|_| dice.roll(2) == 0).unwrap_or(id);
            if self.rt.state.open_items.active() != Some(id) {
                let item = self.rt.state.open_items.get(id).expect("an open item");
                self.closed.push(item.title.clone());
            }
            self.rt.update(move |s, _| s.close_item(id));
        } else {
            self.closed.clear();
            let linked = linked.to_path_buf();
            self.rt.update(|s, _| s.open_worktree_repository(linked));
        }
        rest(&mut self.rt);
    }

    /// The next step: one that does something in the state the window is in.
    fn next(&self, dice: &mut Dice) -> &'static str {
        let s = &self.rt.state;
        let (dialog, covered) = (s.dialog_open(), s.covers_review());
        let waits = s.is_loading() || s.is_opening_repository();
        if self.versions
            && !dialog
            && !covered
            && (s.reads_old_version() || s.reads_commit())
            && dice.roll(5) == 0
        {
            return ["mark", "comment"][dice.roll(2) as usize];
        }
        loop {
            return match dice.roll(if self.versions { 44 } else { 36 }) {
                0..=6 if waits => "answer",
                7 if waits => "all",
                8..=9 if dialog || covered => "Esc",
                _ if dialog => continue,
                10..=12 => ["⌘1", "⌘2", "⌘3"][dice.roll(3) as usize],
                13..=14 => "Q",
                15 => "⌘k",
                16 => "⌘l",
                17 => "close",
                _ if covered => continue,
                18..=21 => WindowTab::ALL[dice.roll(4) as usize].digit(),
                22 => "r",
                23 => "edit",
                24 => "comment",
                25 => "mark",
                26 => "whitespace",
                27 => "context",
                28 => "\\",
                29 => "H",
                30 => "type",
                31 => "open",
                32 => "commit",
                33 => "Tab",
                34 => "line",
                35 => "b",
                36..=41 => "older",
                42 => "newer",
                43 => "part",
                _ => continue,
            };
        }
    }

    fn step(&mut self, dice: &mut Dice, linked: &Path) {
        let step = self.next(dice);
        self.play(step, dice, linked);
        if ["⌘1", "⌘2", "⌘3"].contains(&step)
            && self.rt.state.on_its_way.is_some()
            && dice.roll(3) == 0
        {
            self.play("close", dice, linked);
        }
        // Often the tab is left before the answer to what was just done there.
        let read_again = ["r", "edit", "comment", "mark", "whitespace", "context"];
        if read_again.contains(&step) && dice.roll(2) == 0 {
            for _ in 0..dice.roll(3) {
                self.play("answer", dice, linked);
            }
            if !self.rt.state.covers_review() && !self.rt.state.dialog_open() {
                let tab = WindowTab::ALL[dice.roll(4) as usize].digit();
                self.play(tab, dice, linked);
            }
        }
    }

    fn play(&mut self, step: &'static str, dice: &mut Dice, linked: &Path) {
        self.steps.push(step.to_string());
        let s = &self.rt.state;
        let only_read = s.reads_old_version() || s.reads_commit();
        let writes = ["mark", "comment"].contains(&step) && only_read;
        let before = writes.then(|| written(&self.rt.state));
        let rt = &mut self.rt;
        match step {
            "answer" => {
                let dialog = rt.state.dialog_open();
                answer(rt);
                let stays = !dialog || rt.state.dialog_open();
                assert!(stays, "an answer closed a dialog, {}", self.last());
            }
            "all" => deliver(rt),
            "Esc" => press(rt, Key::Escape, plain()),
            "Tab" => press(rt, Key::Tab, plain()),
            "close" => self.close_item(dice, linked),
            "edit" => {
                self.edits += 1;
                edit_on_disk(&rt.state, PRICING, &format!("edit {}", self.edits));
                text_key(rt, "r");
            }
            "comment" => {
                comment(rt);
            }
            "mark" => {
                rt.update(|s, _| s.toggle_focused_file_reviewed());
                rest(rt);
            }
            "whitespace" => {
                rt.update(|s, _| s.toggle_whitespace());
                rest(rt);
            }
            "context" => {
                rt.update(|s, _| s.toggle_full_context());
                rest(rt);
            }
            "commit" => self.read_commit(dice),
            "older" | "newer" => {
                if rt.state.tab() == WindowTab::Code && !rt.state.file_time_open() {
                    text_key(rt, "H");
                }
                text_key(rt, if step == "older" { "<" } else { ">" });
            }
            "part" => {
                let parts = rt.state.scopes();
                if !parts.is_empty() {
                    let part = parts[dice.roll(parts.len() as u64) as usize].target.clone();
                    rt.update(|s, _| s.request_target_switch(part));
                    rest(rt);
                }
            }
            "type" => self.type_text(dice),
            "open" => match rt.state.tab() {
                WindowTab::Code => {
                    let path = [PRICING, PRICING_TEST][dice.roll(2) as usize];
                    open_match(rt, path, dice.roll(4) as u32 + 1);
                }
                WindowTab::Changes if !rt.state.entries.is_empty() => {
                    let at = dice.roll(rt.state.entries.len() as u64) as usize;
                    let path = rt.state.entries[at].stat.path.clone();
                    rt.update(move |s, _| s.select_file(&path));
                    rest(rt);
                }
                _ => {}
            },
            "line" => {
                let line = dice.roll(100) as u32 + 1;
                let path = rt.state.shown_path().map(str::to_string);
                if let Some(path) = path.filter(|_| rt.state.tab_shows_file()) {
                    rt.update(|s, tx| {
                        s.navigate_to_target(path, line, DiffSide::New, true, Some(tx));
                    });
                    rest(rt);
                }
            }
            chord if chord.starts_with('⌘') => {
                let key = chord.trim_start_matches('⌘').to_string();
                press(rt, Key::Text(key), command());
            }
            key => text_key(rt, key),
        }
        if self.rt.state.switch_awaits_answer() {
            press(&mut self.rt, Key::Escape, plain());
        }
        if let Some(before) = before {
            self.refused += 1;
            let after = written(&self.rt.state);
            assert_eq!(
                after,
                before,
                "written for an older version, {}",
                self.last()
            );
        }
        self.check();
    }
}

fn play_freely(seed: u64, count: usize) {
    play_with(seed, count, false);
}

/// Returns how often a mark or a comment was asked for on an older version.
fn play_with(seed: u64, count: usize, versions: bool) -> usize {
    let (fx, rt, _) = three_items();
    let linked = fx._dir.path().join("linked");
    let mut dice = Dice(seed);
    let mut play = FreePlay {
        rt,
        steps: Vec::new(),
        edits: 0,
        closed: Vec::new(),
        versions,
        refused: 0,
    };
    for _ in 0..count {
        play.step(&mut dice, &linked);
    }
    play.refused
}

/// Older versions of a file and parts of the review in between everything else: the pane never
/// shows another version than it says, and nothing is written for one that is not of now.
#[test]
fn random_steps_through_versions_and_parts_write_nothing_for_an_older_version() {
    assert!(play_with(0x9e37_79b9_7f4a_7c15, 160, true) > 0);
}

#[test]
fn other_random_steps_through_versions_and_parts_write_nothing_for_an_older_version() {
    assert!(play_with(0x36fb_efaa_6fb1_25e3, 160, true) > 0);
}

// Each of these runs fails when one of the faults it was made for is put back.

#[test]
fn random_steps_show_the_right_file_and_keep_the_keyboard() {
    play_freely(0x736a_e31d_6e46_1e0d, 120);
}

#[test]
fn other_random_steps_show_the_right_file_and_keep_the_keyboard() {
    play_freely(0x9351_7228_6182_d787, 120);
}

#[test]
fn more_random_steps_show_the_right_file_and_keep_the_keyboard() {
    play_freely(0x36fb_efaa_6fb1_25e3, 120);
}

#[test]
fn still_more_random_steps_show_the_right_file_and_keep_the_keyboard() {
    play_freely(0x913c_9902_ba83_800b, 120);
}
