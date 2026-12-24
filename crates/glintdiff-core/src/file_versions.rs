//! One file as different commits have it: the version of a commit with what that commit changed
//! in it, and the line of one version that a line of another one is.
//!
//! A frontend that shows a file through time picks its versions from
//! [`history::file_history`](crate::history::file_history) and asks the worker for one of them
//! (`WorkerReq::LoadFileVersion`). The reader stays on the line they were on: which line that
//! is in the other version comes from comparing the two texts (`WorkerReq::FindLine`), never
//! from the number alone, because lines above it come and go. Both read the object database
//! or the working tree and are for the worker thread.
//!
//! What one commit did to a file is a diff as well ([`ReviewWorkspace::load_commit_file`]). It is
//! for reading: it belongs to no review, so it has no marks and no comments, and the review that
//! is open stays as it is.

use crate::diff::{DiffOptions, compute_file_diff, line_across};
use crate::error::{CoreError, Result};
use crate::git::FileChangeStat;
use crate::git::{DiffTarget, SourceFileBlob};
use crate::history::{change_of, context_of_commit, in_first_parent, short_id};
use crate::shown_file::ShownFile;
use crate::store::DerivedStatus;
use crate::workspace_view::SourceDiffGutter;
use crate::{FileHunkProgress, FocusedFileView, ReadFile, ReviewWorkspace, SourceFileView};
use std::sync::Arc;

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

    /// What the commit `rev` changed in the file at `path`, against its first parent. `row` is
    /// the file's row among the changes of that commit, when the caller has it
    /// ([`CommitDetail::files`](crate::history::CommitDetail::files)). An error for a file the
    /// commit did not change.
    pub fn load_commit_file(
        &self,
        rev: &str,
        path: &str,
        row: Option<&FileChangeStat>,
        diff_opts: &DiffOptions,
        allow_large: bool,
    ) -> Result<FocusedFileView> {
        let context = context_of_commit(&self.git, rev)?;
        let row = match row.filter(|row| row.path == path) {
            Some(row) => row.clone(),
            None => change_of(&self.git, context.clone(), path)?.ok_or_else(|| {
                CoreError::Git(format!("{} does not change `{path}`.", short_id(rev)))
            })?,
        };
        let mut stat = if row.is_submodule() {
            self.completed_stat(&row)?.into_owned()
        } else {
            row
        };
        let blobs = self.git.load_file_blobs(
            &context,
            &DiffTarget::CommittedOnly,
            &stat,
            allow_large,
            None,
        )?;
        if !stat.is_submodule() {
            stat.apply_stats(blobs.stats_of(&stat));
        }
        let read = ReadFile {
            stat,
            blobs: Arc::new(blobs),
            since_snapshot: false,
            behind: false,
        };
        let diff = Self::diff_of(&read, diff_opts);
        let ReadFile { stat, blobs, .. } = read;
        let hunks = diff.hunks.len();
        let (symbols, changed_symbols) = Self::symbols_of(&stat, &blobs, &diff);
        Ok(FocusedFileView {
            preview: Self::preview_of(&stat, &blobs),
            symbols,
            changed_symbols,
            stat,
            blobs,
            diff,
            hunk_statuses: vec![DerivedStatus::Unreviewed; hunks],
            hunk_progress: FileHunkProgress {
                total_hunks: hunks,
                ..FileHunkProgress::default()
            },
            file_status: DerivedStatus::Unreviewed,
            shown_reviewed: false,
            comments: Vec::new(),
        })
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

    /// [`Self::line_in_version`] for a file that can have another name there: `other_name`, which
    /// counts only where the file of the first name is missing. Returns the name it has.
    pub fn line_under_either_name(
        &self,
        from: &LineIn,
        line: u32,
        to: &FileVersion,
        other_name: Option<&str>,
        allow_large: bool,
    ) -> (String, Result<u32>) {
        let renamed = other_name.map(|name| FileVersion {
            path: name.to_string(),
            ..to.clone()
        });
        let is_there = |version: &FileVersion| {
            let blob = self.blob_of_version(version, false);
            // One over the load limit has no bytes and is there all the same.
            blob.is_ok_and(|blob| blob.bytes.is_some() || blob.truncated)
        };
        let renamed = renamed.filter(|renamed| !is_there(to) && is_there(renamed));
        let to = renamed.as_ref().unwrap_or(to);
        let line = self.line_in_version(from, line, to, allow_large);
        (to.path.clone(), line)
    }

    fn blob_of_version(&self, version: &FileVersion, allow_large: bool) -> Result<SourceFileBlob> {
        let path = &version.path;
        match &version.rev {
            Some(rev) => self.git.read_repo_file_at_rev(path, rev, allow_large),
            None => self
                .git
                .read_repo_file(&self.context, &version.target, path, allow_large),
        }
    }

    fn text_of_version(&self, version: &FileVersion, allow_large: bool) -> Result<String> {
        let path = &version.path;
        let blob = self.blob_of_version(version, allow_large)?;
        if blob.truncated || blob.bytes.is_none() || blob.is_binary {
            return Err(no_lines(path));
        }
        Ok(blob.text)
    }
}

fn no_lines(path: &str) -> CoreError {
    CoreError::Git(format!("`{path}` has no lines."))
}
