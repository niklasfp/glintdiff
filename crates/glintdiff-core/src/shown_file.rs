//! The version of a file the reviewer is reading, kept on screen while the file on disk moves
//! on. An agent in Code Mode changes files while the reviewer reads them, and the text in the
//! pane must not move or change until the reviewer asks for it.
//!
//! A frontend sends the version it shows ([`ShownFile`]) with every request to load that file
//! again (after a mark, a comment, another context width, the other view). The worker reads
//! the file as always, and where the content is another one it answers with the diff or source
//! of the version that was sent, and says so (`behind`). Only a reread
//! ([`Reading::ask_to_reread`]: `r`, or another set of changes) or opening another file shows
//! what is on disk.
//!
//! [`Reading`] is what a frontend keeps about it, one per frontend: whether the next load
//! rereads, whether the text on screen is behind the disk, and the sentence that names the file
//! when it changed while an agent was at work. Nothing here reads a file.

use std::sync::Arc;

use crate::assistant::chat::AssistantChat;
use crate::assistant::code_mode::UNNAMED_AGENT;
use crate::git::{DiffTarget, FileBlobs, FileChangeStat, SourceFileBlob};
use crate::link_preview::card_line;
use crate::{FocusedFileView, SourceFileView};

/// The version of a file a pane shows. Cheap to make and to send: the content is shared with
/// the view it is of.
#[derive(Clone, Debug)]
pub enum ShownFile {
    /// Both sides of a changed file, with the row review marks are stored against.
    Diff {
        stat: Box<FileChangeStat>,
        blobs: Arc<FileBlobs>,
    },
    /// The text of the Source view.
    Source(Arc<SourceFileBlob>),
}

impl ShownFile {
    /// `None` when the pane shows no content of the file (it was too large to read), so
    /// there is nothing to keep.
    pub fn of_diff(view: &FocusedFileView) -> Option<Self> {
        (!view.blobs.truncated && !view.stat.is_submodule()).then(|| Self::Diff {
            stat: Box::new(view.stat.clone()),
            blobs: Arc::clone(&view.blobs),
        })
    }

    pub fn of_source(view: &SourceFileView) -> Option<Self> {
        (!view.blob.truncated && view.blob.bytes.is_some())
            .then(|| Self::Source(Arc::clone(&view.blob)))
    }

    pub fn path(&self) -> &str {
        match self {
            Self::Diff { stat, .. } => &stat.path,
            Self::Source(blob) => &blob.path,
        }
    }

    /// The file's content as shown; `None` for a diff that shows the file as deleted.
    pub(crate) fn content(&self) -> Option<&[u8]> {
        match self {
            Self::Diff { blobs, .. } => blobs.new_bytes.as_deref(),
            Self::Source(blob) => blob.bytes.as_deref(),
        }
    }

    /// Whether the content was read from the working tree, in a review of `target`. The Source
    /// view of a deleted file shows the last version the commit has, which was not.
    pub(crate) fn is_from_disk(&self, target: &DiffTarget) -> bool {
        match self {
            Self::Diff { blobs, .. } => target.includes_working_tree() && blobs.new_bytes.is_some(),
            Self::Source(blob) => blob.from_disk,
        }
    }

    /// Whether the file is another one than shown, where `now` is what the Source view reads:
    /// other content, or a file that is gone from the working tree although the commit still
    /// has the very text on screen.
    pub(crate) fn is_behind_source(&self, now: &SourceFileBlob, target: &DiffTarget) -> bool {
        now.bytes.as_deref() != self.content() || (self.is_from_disk(target) && !now.from_disk)
    }
}

/// Who a change of the file on screen can be laid on. The reviewer, a build or another program
/// can write to the working tree while an agent works there, so a change that was noticed
/// during its answer is not yet its doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangedBy {
    /// No agent was at work, or the change is from before it started.
    Unknown,
    /// This agent was at work, and nothing says it was the one.
    WhileAtWork(&'static str),
    /// This agent finished an edit of the file ([`AssistantChat::wrote_file`]).
    Agent(&'static str),
}

impl ChangedBy {
    /// For the file at `path`: `agent` is the one at work, `chat` its conversation.
    pub fn of(agent: Option<&'static str>, chat: &AssistantChat, path: &str) -> Self {
        match agent {
            None => Self::Unknown,
            Some(agent) if chat.wrote_file(path) => Self::Agent(agent),
            Some(agent) => Self::WhileAtWork(agent),
        }
    }
}

/// A file whose content is another one than the text on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Behind {
    path: String,
    by: ChangedBy,
}

/// What a frontend knows about the version it shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reading {
    /// The next change list that arrives is followed by a load that rereads.
    asked: bool,
    /// That load, by its sequence number: until it or a later one arrives, nothing is kept.
    fresh_from: Option<u64>,
    behind: Option<Behind>,
}

impl Reading {
    /// The next load of the file on screen shows what is there now: the reviewer pressed `r`,
    /// or other changes are shown.
    pub fn ask_to_reread(&mut self) {
        self.asked = true;
    }

    /// The change list arrived, and the file on screen is loaded next as `next_load`. Says
    /// whether that load rereads.
    pub fn list_arrived(&mut self, next_load: u64) -> bool {
        let rereads = std::mem::take(&mut self.asked);
        if rereads {
            self.fresh_from = Some(next_load);
        }
        rereads
    }

    /// The change list that was to be followed by a reread did not arrive: the pane goes on
    /// showing what it shows.
    pub fn reread_failed(&mut self) {
        self.asked = false;
    }

    /// The version to send with a load of `path`: the one shown, when it is of that file and
    /// the load is no reread.
    pub fn hold(&self, path: &str, shown: Option<ShownFile>) -> Option<ShownFile> {
        let rereads = self.asked || self.fresh_from.is_some();
        shown.filter(|shown| !rereads && shown.path() == path)
    }

    /// The load `seq`, of `path`, arrived; `behind` as the worker said.
    pub fn loaded(&mut self, seq: u64, path: &str, behind: bool, by: ChangedBy) {
        if self.fresh_from.is_some_and(|fresh| seq >= fresh) {
            self.fresh_from = None;
        }
        self.compared(path, behind, by);
    }

    /// The text of `path` on screen was compared with the file. A file that was behind already
    /// stays as it was noticed first, so an agent that starts to work later was not at work
    /// when it changed; only an edit of the agent's own names it after all.
    pub fn compared(&mut self, path: &str, changed: bool, by: ChangedBy) {
        let known = self.behind.as_ref().is_some_and(|b| b.path == path);
        if !changed {
            self.behind = None;
        } else if !known || matches!(by, ChangedBy::Agent(_)) {
            self.behind = Some(Behind {
                path: path.to_string(),
                by,
            });
        }
    }

    /// Whether the text of `path` on screen is behind the file.
    pub fn is_behind(&self, path: &str) -> bool {
        self.behind.as_ref().is_some_and(|b| b.path == path)
    }

    /// What the banner says when the file on screen, `path`, changed while an agent was at
    /// work: that the agent changed it only when it did.
    pub fn notice(&self, path: &str) -> Option<String> {
        let behind = self.behind.as_ref().filter(|b| b.path == path)?;
        let file = file_name(path);
        let changed = match behind.by {
            ChangedBy::Unknown => return None,
            ChangedBy::Agent(agent) => format!("{agent} changed {file}."),
            ChangedBy::WhileAtWork(UNNAMED_AGENT) => {
                format!("{file} changed while the agent was working.")
            }
            ChangedBy::WhileAtWork(agent) => format!("{file} changed while {agent} was working."),
        };
        Some(format!(
            "{changed} You are still reading the text from before."
        ))
    }
}

/// The most of a file name a sentence shows.
const MAX_NAME_CHARS: usize = 60;

/// The file name of `path` as a sentence names it: on one line and not too long.
pub(crate) fn file_name(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).find(|part| !part.is_empty());
    card_line(name.unwrap_or(path), MAX_NAME_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(path: &str, text: &str) -> ShownFile {
        ShownFile::Source(Arc::new(SourceFileBlob {
            path: path.to_string(),
            bytes: Some(text.as_bytes().to_vec()),
            text: text.to_string(),
            is_binary: false,
            truncated: false,
            size: text.len() as u64,
            from_disk: true,
        }))
    }

    #[test]
    fn the_shown_version_goes_with_a_load_of_its_own_file_until_a_reread() {
        let mut reading = Reading::default();
        let shown = || Some(source("src/a.rs", "one\n"));
        assert!(reading.hold("src/a.rs", shown()).is_some());
        assert!(reading.hold("src/b.rs", shown()).is_none());
        assert!(reading.hold("src/a.rs", None).is_none());

        // `r` while a load that kept the version is still on its way: that answer does not use
        // the reread up.
        reading.ask_to_reread();
        assert!(reading.hold("src/a.rs", shown()).is_none());
        reading.loaded(4, "src/a.rs", true, ChangedBy::Unknown);
        assert!(reading.list_arrived(5));
        assert!(reading.hold("src/a.rs", shown()).is_none());
        reading.loaded(4, "src/a.rs", true, ChangedBy::Unknown);
        assert!(reading.hold("src/a.rs", shown()).is_none());
        // Once it, or a later load, has arrived, what is shown is kept again.
        reading.loaded(6, "src/a.rs", false, ChangedBy::Unknown);
        assert!(reading.hold("src/a.rs", shown()).is_some());
        assert!(!reading.list_arrived(7));

        reading.ask_to_reread();
        reading.reread_failed();
        assert!(reading.hold("src/a.rs", shown()).is_some());
    }

    const OPENCODE: ChangedBy = ChangedBy::Agent("opencode");

    #[test]
    fn the_notice_names_the_file_an_agent_changed_and_nothing_else() {
        let mut reading = Reading::default();
        assert_eq!(reading.notice("src/client.rs"), None);
        reading.compared("src/client.rs", true, OPENCODE);
        assert_eq!(
            reading.notice("src/client.rs").as_deref(),
            Some("opencode changed client.rs. You are still reading the text from before.")
        );
        assert_eq!(reading.notice("src/other.rs"), None);
        // Loaded again without a reread, still behind: said as before.
        reading.loaded(1, "src/client.rs", true, ChangedBy::Unknown);
        assert!(reading.notice("src/client.rs").is_some());
        // Reread.
        reading.ask_to_reread();
        reading.list_arrived(2);
        reading.loaded(2, "src/client.rs", false, OPENCODE);
        assert_eq!(reading.notice("src/client.rs"), None);
        assert!(!reading.is_behind("src/client.rs"));
    }

    #[test]
    fn a_change_is_laid_on_the_agent_only_when_it_wrote_the_file() {
        let mut reading = Reading::default();
        reading.compared("a.rs", true, ChangedBy::WhileAtWork("opencode"));
        assert_eq!(
            reading.notice("a.rs").as_deref(),
            Some(
                "a.rs changed while opencode was working. You are still reading the text from \
                 before."
            )
        );
        // The file was seen to change before the agent said that its edit was done.
        reading.compared("a.rs", true, OPENCODE);
        assert!(
            reading
                .notice("a.rs")
                .unwrap()
                .starts_with("opencode changed a.rs.")
        );
        reading.compared("a.rs", true, ChangedBy::WhileAtWork("opencode"));
        assert!(
            reading
                .notice("a.rs")
                .unwrap()
                .starts_with("opencode changed a.rs.")
        );

        reading.compared("b.rs", true, ChangedBy::WhileAtWork(UNNAMED_AGENT));
        assert!(
            reading
                .notice("b.rs")
                .unwrap()
                .starts_with("b.rs changed while the agent was working.")
        );
    }

    #[test]
    fn a_file_that_was_behind_before_the_agent_started_did_not_change_while_it_worked() {
        let mut reading = Reading::default();
        reading.compared("a.rs", true, ChangedBy::Unknown);
        reading.compared("a.rs", true, ChangedBy::WhileAtWork("Codex"));
        assert!(reading.is_behind("a.rs"));
        assert_eq!(reading.notice("a.rs"), None);
        // Its own edit of the file is its doing all the same, and another file is another
        // matter.
        reading.compared("a.rs", true, ChangedBy::Agent("Codex"));
        assert!(reading.notice("a.rs").is_some());
        reading.compared("b.rs", true, ChangedBy::WhileAtWork("Codex"));
        assert!(reading.notice("b.rs").is_some());
    }

    #[test]
    fn a_file_name_cannot_break_the_sentence() {
        assert_eq!(file_name("src/a\nb\u{202e}c.rs"), "a b c.rs");
        assert_eq!(file_name("dir/"), "dir");
        assert!(file_name(&"x".repeat(500)).chars().count() <= MAX_NAME_CHARS);
    }
}
