//! One file as different commits have it: the version of a commit with what that commit changed
//! in it, and the line of one version that a line of another one is.
//!
//! A frontend that shows a file through time picks its versions from
//! [`history::file_history`](crate::history::file_history) and asks the worker for one of them
//! (`WorkerReq::LoadFileVersion`). The reader stays on the line they were on: which line that
//! is in the other version comes from comparing the two texts (`WorkerReq::FindLine`), never
//! from the number alone, because lines above it come and go. Both read the object database
//! or the working tree and are for the worker thread.

use crate::diff::{DiffOptions, compute_file_diff, line_across};
use crate::error::{CoreError, Result};
use crate::git::DiffTarget;
use crate::history::in_first_parent;
use crate::shown_file::ShownFile;
use crate::workspace_view::SourceDiffGutter;
use crate::{ReviewWorkspace, SourceFileView};

/// A version of a file: of the commit `rev`, or the one the changes `target` show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileVersion {
    pub path: String,
    pub rev: Option<String>,
    pub target: DiffTarget,
}

/// The text a line is counted in: the one on screen, or a version that was read before.
#[derive(Clone, Debug)]
pub enum LineIn {
    Shown(ShownFile),
    Version(FileVersion),
}

impl ReviewWorkspace {
    /// The file at `path` as the commit `rev` has it, and the lines that commit changed in it
    /// against its first parent, where it can have had another path. A file the commit did not
    /// touch has no line marked.
    pub fn load_file_version(
        &self,
        path: &str,
        rev: &str,
        allow_large: bool,
    ) -> Result<(SourceFileView, SourceDiffGutter)> {
        let source = self.load_source_file_at_rev(path, rev, allow_large)?;
        let gutter = if source.blob.is_binary || source.blob.truncated {
            SourceDiffGutter::default()
        } else {
            let before = self.text_before(path, rev, allow_large);
            let diff = compute_file_diff(
                path,
                None,
                before.as_deref().unwrap_or_default(),
                &source.blob.text,
                &DiffOptions::default(),
            );
            SourceDiffGutter::compute(path, &diff, &[])
        };
        Ok((source, gutter))
    }

    /// The text of `path` in the first parent of `rev`. `None` for a file the commit added, one
    /// that is not text there, and the first commit.
    fn text_before(&self, path: &str, rev: &str, allow_large: bool) -> Option<String> {
        let (parent, path) = in_first_parent(&self.git, rev, path)?;
        let blob = self
            .git
            .read_repo_file_at_rev(&path, &parent, allow_large)
            .ok()?;
        (!blob.is_binary && !blob.truncated).then_some(blob.text)
    }

    /// The line of `to` that line `line` of `from` is: the same line where it is unchanged,
    /// else the one that stands in its place. An error when either side has no text to
    /// compare: a file that is not there, is not text, or is over the load limit, unless
    /// `allow_large` says that the reader loads it whole.
    pub fn line_in_version(
        &self,
        from: &LineIn,
        line: u32,
        to: &FileVersion,
        allow_large: bool,
    ) -> Result<u32> {
        let from = match from {
            LineIn::Shown(shown) => shown
                .content()
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                .ok_or_else(|| no_lines(shown.path())),
            LineIn::Version(version) => self.text_of_version(version, allow_large),
        }?;
        let to = self.text_of_version(to, allow_large)?;
        Ok(line_across(&from, &to, line))
    }

    fn text_of_version(&self, version: &FileVersion, allow_large: bool) -> Result<String> {
        let path = &version.path;
        let blob = match &version.rev {
            Some(rev) => self.git.read_repo_file_at_rev(path, rev, allow_large),
            None => self
                .git
                .read_repo_file(&self.context, &version.target, path, allow_large),
        }?;
        if blob.truncated || blob.bytes.is_none() || blob.is_binary {
            return Err(no_lines(path));
        }
        Ok(blob.text)
    }
}

fn no_lines(path: &str) -> CoreError {
    CoreError::Git(format!("`{path}` has no lines."))
}
