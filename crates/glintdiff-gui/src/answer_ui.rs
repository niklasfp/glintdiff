//! The assistant's answers as the desktop app draws them: the pieces
//! `glintdiff_core::assistant::answer` prepares when their text arrives, each cut at its alerts
//! like a comment's body and drawn as one (`description_ui`).

use glintdiff_core::assistant::Citation;
use glintdiff_core::assistant::answer::Answers;
use glintdiff_core::store::DiffSide;
use rune::Tx;

use crate::AppState;
use crate::description_ui::CommentBody;
use crate::markdown_ui::share_address_search;

/// The answers of one conversation.
pub type AnswerBodies = Answers<CommentBody>;

impl AppState {
    /// Prepares what is new in the answers of both conversations. Called by the poll of every
    /// frame and whenever a conversation is replaced, never while the view is built; what was
    /// prepared before is kept.
    pub fn refresh_answers(&mut self) {
        let (entries, files) = (&self.entries, &self.repo_files);
        let is_known_path = |path: &str| {
            entries.iter().any(|entry| entry.stat.path == path)
                || files.iter().any(|file| file == path)
        };
        let mut changed = false;
        for (chat, answers) in [
            (&self.assistant, &mut self.assistant_answers),
            (&self.code_assistant, &mut self.code_answers),
        ] {
            changed |= answers.refresh(
                &chat.entries,
                &self.external.links,
                &is_known_path,
                &mut CommentBody::new,
            );
        }
        if changed {
            let bodies = self.assistant_answers.values_mut();
            let bodies = bodies.chain(self.code_answers.values_mut());
            share_address_search(bodies.map(|body| &mut body.document));
        }
    }

    /// Prepares the answers again: which of the places they name are in the review changed.
    pub(crate) fn answer_places_changed(&mut self) {
        self.assistant_answers.forget();
        self.code_answers.forget();
    }

    /// The answers of the conversation the `AI` tab shows.
    pub fn shown_answers(&self) -> &AnswerBodies {
        if self.code_mode() {
            &self.code_answers
        } else {
            &self.assistant_answers
        }
    }

    /// Goes to a place an answer names.
    pub(crate) fn go_to_place(&mut self, place: Citation, tx: &mut Tx) {
        self.navigate_to_target(place.path, place.line, DiffSide::New, true, Some(tx));
    }
}
