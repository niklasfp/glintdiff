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
    /// The item that is being closed: it goes away when it is left for what was asked for.
    pub(crate) closes: Option<u64>,
    /// The item that is only on the way to a pull request of its repository: nobody asked for
    /// the branch that is checked out there.
    pub(crate) passes: Option<u64>,
    /// Home or the Review Queue page was opened since: it stays when what was asked for comes.
    pub(crate) covered: bool,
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
            ..OnItsWay::default()
        });
    }

    /// Home or the Review Queue page comes on screen.
    pub(crate) fn note_covered(&mut self) {
        if self.something_is_on_its_way() {
            self.on_its_way.get_or_insert_default().covered = true;
        }
    }

    /// Whether Home or the page was opened after what is on its way was asked for.
    pub(crate) fn covered_since_asked(&self) -> bool {
        self.on_its_way.is_some_and(|asked| asked.covered)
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
    }
}
