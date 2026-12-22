//! When the window asks Rune to give back what a view that is gone kept warm
//! ([`Tx::request_cold_trim`]): the text layouts, memos and spare layers a scrolled file leaves
//! behind, which otherwise wait for the window to rest or for Rune's own ceilings.
//!
//! It is asked for once when a repository is closed or replaced, and once when a large file
//! leaves the main pane. An ordinary switch between files asks for nothing: what it leaves is
//! small, and is what makes going back to the file quick.

use glintdiff_core::MAX_SYNTAX_HIGHLIGHT_BYTES;
use rune::Tx;

use crate::{AppState, MainViewMode};

/// A file is large when one side of it, as it was loaded, is over the size up to which the core
/// parses a whole file (256 KiB, several thousand lines). `MAX_FILE_BYTES` would be no use
/// here: a file is cut off at that size unless the reviewer loads it whole.
pub(crate) const LARGE_FILE_BYTES: usize = MAX_SYNTAX_HIGHLIGHT_BYTES;

/// What was left since the last frame, one per window.
#[derive(Debug, Default)]
pub(crate) struct ColdTrim {
    /// The repository this window showed is gone.
    repository_left: bool,
    /// The large file the main pane shows.
    large_shown: Option<String>,
    /// How many trims were asked for: Rune keeps the request to itself.
    #[cfg(test)]
    pub(crate) requests: usize,
}

impl ColdTrim {
    /// The window is about to show another repository, or none: a trim is owed for this one.
    pub(crate) fn repository_left(&mut self) {
        self.repository_left = true;
        self.large_shown = None;
    }

    /// Takes in what the main pane shows now (its path and how much of it is loaded) and says
    /// whether something was left that is worth a trim. The same file loaded again, or shown in
    /// its other view, has not been left, also when what is loaded of it now is small.
    fn settle(&mut self, shown: Option<(&str, usize)>) -> bool {
        let left_large = self
            .large_shown
            .as_deref()
            .is_some_and(|large| shown.is_none_or(|(path, _)| path != large));
        match shown {
            Some((path, bytes)) if bytes > LARGE_FILE_BYTES => {
                if self.large_shown.as_deref() != Some(path) {
                    self.large_shown = Some(path.to_string());
                }
            }
            Some((path, _)) if self.large_shown.as_deref() == Some(path) => {}
            _ => self.large_shown = None,
        }
        std::mem::take(&mut self.repository_left) || left_large
    }
}

impl AppState {
    /// Asks for a trim when a repository or a large file was left since the last poll. Called
    /// by the poll after everything that can replace what the window shows, so the frame that
    /// no longer draws it is the one Rune trims after.
    pub(crate) fn trim_what_was_left(&mut self, tx: &mut Tx) {
        let mut trim = std::mem::take(&mut self.cold_trim);
        if trim.settle(self.shown_file_size()) {
            tx.request_cold_trim();
            #[cfg(test)]
            {
                trim.requests += 1;
            }
        }
        self.cold_trim = trim;
    }

    /// The path of the file in the main pane and the size of its larger loaded side.
    fn shown_file_size(&self) -> Option<(&str, usize)> {
        let size = |text: &str, bytes: &Option<Vec<u8>>| {
            text.len().max(bytes.as_ref().map_or(0, Vec::len))
        };
        let bytes = match self.main_view_mode {
            MainViewMode::Source => {
                let blob = &self.source_view.as_ref()?.blob;
                size(&blob.text, &blob.bytes)
            }
            MainViewMode::Diff => {
                let blobs = &self.focused.as_ref()?.blobs;
                size(&blobs.old_text, &blobs.old_bytes).max(size(&blobs.new_text, &blobs.new_bytes))
            }
        };
        Some((self.shown_path()?, bytes))
    }
}
