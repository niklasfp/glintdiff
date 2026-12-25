//! The line the reader is on, through every version of the file, reloads, tabs and jumps while
//! the answers are held back. The file has another number for the line in every version, so a
//! number that is taken from one version into another shows at once: what is compared is the text
//! of the line, which is known from the start, and never the line the app came to.

use super::super::changes::git_in;
use super::super::code::{PARSER, READER, code_on, go_to, line_text, versions_fixture};
use super::*;

/// A part of a file that every version of it has.
fn some_constant(dice: &mut Dice) -> u32 {
    let of = dice.roll(150) as u32;
    if of < 70 { 120 + of } else { 210 + of - 70 }
}

/// Where the reader is in the file of an item.
#[derive(Clone, Copy, Debug, PartialEq)]
struct At {
    tab: WindowTab,
    /// `LINE_<n>`, whatever its number.
    code: u32,
    /// The same in Changes. `None` while the file was written beside it and Changes, which goes
    /// on at the same number, can be on another line.
    changes: Option<u32>,
    /// The line of Code when an older version was asked for: `H` closes the commits and is back
    /// there, wherever the reader went in between.
    left: Option<u32>,
    /// The item the files at a commit were opened from: there is nothing to review among them.
    files_of: Option<usize>,
}

struct Lines {
    rt: Runtime<AppState>,
    fx: Fixture,
    items: Vec<At>,
    /// The commits whose files are open, with their items.
    commits: Vec<(String, usize)>,
    /// The item that was asked for last.
    on: usize,
    /// Where `Ctrl-o` leads.
    back: Vec<(WindowTab, u32)>,
    /// `\` was pressed and the line for Changes is worked out: the tab follows. `false` once
    /// something else was asked for, which can have taken its place.
    crossing: Option<bool>,
    /// The file was written while an older version of it shows. The text of now that was left is
    /// what tells the line then, and no text is kept of an item that is not on screen.
    written: bool,
    steps: Vec<String>,
}

const STEPS: [(&str, u64); 16] = [
    ("answer", 22),
    ("all", 6),
    ("r", 14),
    ("<", 14),
    (">", 7),
    ("H", 6),
    ("\\", 8),
    ("2", 3),
    ("4", 5),
    ("3", 2),
    ("write", 4),
    ("move", 6),
    ("jump", 5),
    ("back", 6),
    ("browse", 4),
    ("item", 5),
];

impl Lines {
    fn new() -> Self {
        let fx = versions_fixture();
        let mut rt = code_on(&fx, 250);
        let repo = &fx.config.repo_path;
        let linked = fx._dir.path().join("linked");
        git_in(
            repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat/more",
                linked.to_str().unwrap(),
            ],
        );
        rt.update(|s, _| s.request_worktrees());
        settle(&mut rt);
        let key = rt.state.worktrees.iter().find(|w| !w.is_current);
        let key = key.expect("the linked worktree").key();
        rt.update(move |s, _| s.compare_worktree(&key));
        settle(&mut rt);
        rt.update(|s, _| s.select_file(PARSER));
        settle(&mut rt);
        go_to(&mut rt, 230);
        text_key(&mut rt, "\\");
        settle(&mut rt);
        rt.update(|s, _| s.hold_answers());
        let at = |constant| At {
            tab: WindowTab::Code,
            code: constant,
            changes: Some(constant),
            left: None,
            files_of: None,
        };
        Self {
            rt,
            fx,
            items: vec![at(250), at(230)],
            commits: Vec::new(),
            on: 1,
            back: Vec::new(),
            crossing: None,
            written: false,
            steps: Vec::new(),
        }
    }

    fn last(&self) -> String {
        let from = self.steps.len().saturating_sub(16);
        format!("after {:?}", &self.steps[from..])
    }

    fn at(&mut self) -> &mut At {
        &mut self.items[self.on]
    }

    /// The line the reader has to be on in the tab on screen, as far as it is known.
    fn check(&mut self) {
        let last = self.last();
        let s = &self.rt.state;
        let tab = s.tab();
        if s.is_switching_review() {
            return;
        }
        let crossed = tab == WindowTab::Changes && self.crossing.is_some();
        if crossed {
            self.crossing = None;
            let at = self.at();
            at.tab = tab;
            at.changes = Some(at.code);
        }
        let s = &self.rt.state;
        let at = self.items[self.on];
        assert_eq!(tab, at.tab, "{last}");
        let file = matches!(tab, WindowTab::Changes | WindowTab::Code);
        if !file || s.is_loading() || !s.shown_file_is_current() {
            return;
        }
        self.written &= tab != WindowTab::Code || s.source_rev.is_some();
        let text = line_text(s);
        let want = match tab {
            WindowTab::Changes => at.changes,
            _ => Some(at.code),
        };
        match want {
            Some(constant) => assert!(
                text.starts_with(&format!("pub const LINE_{constant}:")),
                "{tab:?} of item {} is on {text:?} and not on {constant}, {last}",
                self.on + 1,
            ),
            // The number stayed and the text did not: the line it is on by now.
            None => {
                let constant = text.strip_prefix("pub const LINE_");
                let constant = constant.and_then(|rest| rest.split(':').next()?.parse().ok());
                self.at().changes = constant;
            }
        }
    }

    fn all_answers(&mut self) {
        deliver(&mut self.rt);
        let last = self.last();
        if self.crossing.take() == Some(true) {
            assert_eq!(self.rt.state.tab(), WindowTab::Changes, "`\\` {last}");
        }
        assert!(!self.rt.state.is_loading(), "{last}");
        let tab = self.rt.state.tab();
        if tab == WindowTab::Changes && self.at().tab == WindowTab::Code {
            self.crossing = Some(true);
        }
        self.check();
        if self.rt.state.tab_shows_file() {
            assert!(self.rt.state.shown_file_is_current(), "{last}");
            assert_eq!(pane::fault_in_pane(&self.rt.state), None, "{last}");
        }
    }

    /// The step, when it means something where the reader is.
    fn step(&mut self, dice: &mut Dice) {
        let mut roll = dice.roll(STEPS.iter().map(|(_, often)| often).sum());
        let step = STEPS.iter().find(|(_, often)| {
            let is = roll < *often;
            roll = roll.saturating_sub(*often);
            is
        });
        let step = step.unwrap().0;
        let tab = self.rt.state.tab();
        let on_code = tab == WindowTab::Code;
        if matches!(step, "<" | ">" | "H" | "browse" | "write") && !on_code
            || step == "4" && on_code
            || step == "3" && tab == WindowTab::History
            // The diff of a commit has lines of its own, and an item on its way none yet.
            || matches!(step, "\\" | "move" | "jump") && tab == WindowTab::History
            || matches!(step, "\\" | "move" | "jump" | "back") && !self.rt.state.tab_shows_file()
            || matches!(step, "item" | "browse") && self.written
            || matches!(step, "\\" | "2") && self.items[self.on].files_of.is_some()
            || !matches!(step, "answer" | "all") && self.rt.state.is_switching_review()
        {
            return;
        }
        let s = &self.rt.state;
        if s.code.now.is_none() && !s.is_switching_review() {
            self.items[self.on].left = None;
        }
        self.steps.push(format!(
            "{step} ({:?}{}{}{})",
            tab,
            if s.source_rev.is_some() { " older" } else { "" },
            if s.is_read_only_browse() {
                " browsed"
            } else {
                ""
            },
            if s.is_loading() { " …" } else { "" },
        ));
        if !matches!(step, "answer" | "all" | "r")
            && let Some(sure) = &mut self.crossing
        {
            *sure = false;
        }
        match step {
            "answer" => {
                answer(&mut self.rt);
            }
            "all" => return self.all_answers(),
            "r" => text_key(&mut self.rt, "r"),
            "<" => {
                if !self.rt.state.file_time_open() {
                    text_key(&mut self.rt, "H");
                }
                if !self.rt.state.reads_old_version() {
                    let at = self.at();
                    at.left = Some(at.code);
                }
                text_key(&mut self.rt, "<");
            }
            ">" => text_key(&mut self.rt, ">"),
            "H" => {
                let closes = self.rt.state.file_time_open() && self.rt.state.reads_old_version();
                text_key(&mut self.rt, "H");
                let at = self.at();
                if closes && let Some(left) = at.left {
                    at.code = left;
                }
            }
            "\\" if on_code => {
                text_key(&mut self.rt, "\\");
                self.crossing = Some(true);
            }
            "\\" => {
                self.all_answers();
                text_key(&mut self.rt, "\\");
                let at = self.at();
                at.tab = WindowTab::Code;
                // Without a line of its own Code shows the one Changes is on.
                at.code = at.changes.expect("a line of the file");
            }
            "2" | "4" | "3" => {
                text_key(&mut self.rt, step);
                self.crossing = None;
                self.at().tab = WindowTab::from_digit(step).unwrap();
            }
            "write" => self.write(),
            "move" => {
                self.all_answers();
                let constant = some_constant(dice);
                go_to(&mut self.rt, constant);
                self.moved(constant);
            }
            "jump" => {
                self.all_answers();
                if !self.rt.state.tab_shows_file() {
                    return;
                }
                let tab = self.rt.state.tab();
                let from = match tab {
                    WindowTab::Changes => self.at().changes.expect("a line"),
                    _ => self.at().code,
                };
                let constant = some_constant(dice);
                self.rt.update(|s, _| {
                    let here = s.current_jump_location().unwrap();
                    s.jump_history.push(here);
                });
                if self.back.last() != Some(&(tab, from)) {
                    self.back.push((tab, from));
                }
                go_to(&mut self.rt, constant);
                self.moved(constant);
            }
            "back" => {
                let Some((tab, constant)) = self.back.last().copied() else {
                    return;
                };
                if self.rt.state.current_jump_location().is_none() {
                    return;
                }
                self.back.pop();
                press(&mut self.rt, Key::Text("o".into()), ctrl());
                self.crossing = None;
                self.at().tab = tab;
                self.moved(constant);
            }
            "browse" => {
                self.all_answers();
                if self.rt.state.tab() != WindowTab::Code {
                    return;
                }
                let rev = self.rt.state.source_rev.clone();
                if let Some(rev) = rev {
                    if self.rt.state.shown_path() == Some(READER) {
                        return;
                    }
                    text_key(&mut self.rt, "g");
                    text_key(&mut self.rt, "O");
                    self.opens_files_at(rev);
                } else if let Some(from) = self.at().files_of {
                    self.rt.update(|s, _| s.leave_files_at_commit());
                    rest(&mut self.rt);
                    self.goes_to(from);
                }
            }
            "item" => {
                if self.crossing.is_some() {
                    self.all_answers();
                }
                let to = (self.on + 1) % self.items.len();
                item_key(&mut self.rt, &(to + 1).to_string());
                self.goes_to(to);
            }
            _ => unreachable!("{step}"),
        }
        self.check();
    }

    /// The reader went to another line of the tab they are in.
    fn moved(&mut self, constant: u32) {
        let at = self.at();
        match at.tab {
            WindowTab::Changes => at.changes = Some(constant),
            _ => at.code = constant,
        }
    }

    /// The item `to` was asked for. Its jumps are its own.
    fn goes_to(&mut self, to: usize) {
        self.on = to;
        self.back.clear();
        self.crossing = None;
    }

    /// The files at `rev` were asked for at the line the reader is on: an item of its own, or
    /// the one that has them already.
    fn opens_files_at(&mut self, rev: String) {
        let here = *self.at();
        let from = self.on;
        let open = self.commits.iter().find(|(open, _)| *open == rev);
        if let Some((_, at)) = open {
            let at = *at;
            self.goes_to(at);
            let kept = self.items[at].files_of;
            self.items[at] = At {
                tab: WindowTab::Code,
                code: here.code,
                changes: None,
                left: None,
                files_of: kept,
            };
            return;
        }
        self.commits.push((rev, self.items.len()));
        self.items.push(At {
            tab: WindowTab::Code,
            code: here.code,
            changes: None,
            left: None,
            files_of: Some(from),
        });
        self.goes_to(self.items.len() - 1);
    }

    /// The file is written beside the app while an older version of it shows.
    fn write(&mut self) {
        self.all_answers();
        let s = &self.rt.state;
        let reads_disk = s.config.target.includes_working_tree();
        if s.tab() != WindowTab::Code || s.source_rev.is_none() || !reads_disk {
            return;
        }
        let path = self.fx.config.repo_path.join(PARSER);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            format!("// Written beside the app\n// Twice\n{text}"),
        )
        .unwrap();
        self.at().changes = None;
        self.written = true;
        // A position is a number of the text it was saved in.
        self.back.clear();
        self.rt.update(|s, _| s.jump_history = Default::default());
    }
}

fn play_lines(seed: u64, count: usize) {
    let mut dice = Dice(seed);
    let mut lines = Lines::new();
    for _ in 0..count {
        lines.step(&mut dice);
    }
    lines.all_answers();
}

#[test]
fn random_versions_reloads_and_late_answers_keep_the_line() {
    play_lines(0x9e37_79b9_7f4a_7c15, 160);
}

#[test]
fn other_random_versions_reloads_and_late_answers_keep_the_line() {
    play_lines(115_230, 120);
}

#[test]
fn random_versions_before_the_files_at_a_commit_are_there_keep_the_line() {
    play_lines(95_105, 120);
}
