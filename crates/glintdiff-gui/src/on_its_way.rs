//! What the reader asked for that is not on screen yet: another repository, another review or a
//! pull request.
//!
//! It is one value for the whole way. It is made where the reader asks ([`AppState::ask`]), goes
//! along through every step (looking for the clone, opening the repository, the question about
//! unsaved text, fetching, resolving), and is dropped once nothing is on its way any more
//! ([`AppState::settle_on_its_way`]), however that came about: it is on screen, it failed, it was
//! refused or called off. No step says itself that it was the last one, and a step that is added
//! only has to be known to [`AppState::something_is_on_its_way`].

use crate::AppState;

/// What was asked for last, and what the reader has done since.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct OnItsWay {
    /// The item that was asked for, when it is one of the strip.
    pub(crate) item: Option<u64>,
    /// The item that is being closed: it goes away when it is left for what was asked for.
    pub(crate) closes: Option<u64>,
    /// The item that is only on the way to a pull request of its repository: nobody asked for
    /// the branch that is checked out there.
    pub(crate) passes: Option<u64>,
    /// Home was opened since: it stays when what was asked for comes.
    pub(crate) covered: bool,
    /// The dialog it was asked for in, or over, is still open.
    pub(crate) in_dialog: bool,
}

impl AppState {
    /// The reader asks for something else than the review on screen; `closes` is the item that
    /// is closed by it. What was asked for before is overtaken. While a question waits for an
    /// answer nothing can be asked for.
    pub(crate) fn ask(&mut self, closes: Option<u64>) {
        if self.switch_awaits_answer() || self.quit_awaits_answer() {
            return;
        }
        self.stop_opening_repository();
        self.on_its_way = Some(OnItsWay {
            closes,
            in_dialog: self.question_open(),
            ..OnItsWay::default()
        });
    }

    /// Home comes on screen.
    pub(crate) fn note_covered(&mut self) {
        if self.something_is_on_its_way() {
            self.on_its_way.get_or_insert_default().covered = true;
        }
    }

    /// Whether Home was opened after what is on its way was asked for.
    pub(crate) fn covered_since_asked(&self) -> bool {
        self.on_its_way.is_some_and(|asked| asked.covered)
    }

    /// Whether the repository on its way waits for a dialog that was opened after it was asked
    /// for: it would take the dialog away, and what is typed there would run as commands.
    pub(crate) fn repository_waits_for_dialog(&self) -> bool {
        let opened_since = self.on_its_way.is_some_and(|asked| !asked.in_dialog);
        self.is_opening_repository() && self.question_open() && opened_since
    }

    /// Whether a dialog is open, or the card on Home that asks for the name of a view: it is no
    /// dialog, but what is typed there is lost with it all the same.
    fn question_open(&self) -> bool {
        self.dialog_open() || (self.queue.save_view.is_some() && self.shows_home())
    }

    /// What was asked for last, when that is `item` and it is still on its way.
    pub(crate) fn asked_for_item(&self, item: u64) -> Option<OnItsWay> {
        self.on_its_way
            .filter(|asked| asked.item == Some(item) && self.something_is_on_its_way())
    }

    fn something_is_on_its_way(&self) -> bool {
        self.is_opening_repository()
            || self.switch_awaits_answer()
            || self.open_pull_request_is_busy()
            || self.is_switching_review()
    }

    /// Forgets what was asked for once nothing is on its way. Called by every poll.
    pub(crate) fn settle_on_its_way(&mut self) {
        if !self.something_is_on_its_way() {
            self.on_its_way = None;
        }
        let dialog = self.question_open();
        if let Some(asked) = &mut self.on_its_way {
            asked.in_dialog &= dialog;
        }
    }
}
