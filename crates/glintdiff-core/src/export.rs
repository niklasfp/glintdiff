//! Structured Markdown, AI-prompt, and JSON exporters for review notes & branch status.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::comment_labels::{LabelSet, label_order};
use crate::comment_time;
use crate::error::Result;
use crate::git::{DiffTarget, FileChangeStat, GitRepository, RepoContext, SubmoduleChange};
use crate::providers::ExternalReviewContext;
use crate::pull_request::{PullRequestKey, review_branch, review_phrase, review_title};
use crate::references::{IssueReference, PrimaryIssue};
use crate::review_scope::scope_note;
use crate::store::{AnchorKind, CommentState, DerivedStatus, ReviewComment};
use crate::{ReviewProgressSummary, ReviewedFileEntry};
use chrono::{DateTime, FixedOffset, Local, Utc};

/// Output format for `glintdiff export` and in-app clipboard export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    #[default]
    Markdown,
    AiPrompt,
    Json,
}

/// Options controlling exported review reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportOptions {
    pub format: ExportFormat,
    pub include_resolved: bool,
    pub include_file_summary: bool,
    /// The configured labels: a comment's prefix says `(blocking)` or `(non-blocking)` only
    /// where that is not its label's default.
    pub labels: LabelSet,
    /// The time zone the Markdown export writes the times of comments and replies in.
    pub time_zone: ExportTimeZone,
    /// How far the review has come. Without it only the files given are counted.
    pub progress: Option<ExportProgress>,
}

/// How far a review has come, as the apps say it: over all of it, also when only a part of its
/// changes is exported.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ExportProgress {
    /// Which part of the changes is exported, and what is left to review outside of it; `None`
    /// for all changes.
    pub part: Option<String>,
    pub total_files: usize,
    pub reviewed_files: usize,
    pub stale_files: usize,
    pub flagged_files: usize,
    /// The files of which only what the part shows is marked reviewed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reviewed_in_this_part: Vec<String>,
}

impl ExportProgress {
    /// `summary` and `entries` are those of the list that is exported.
    pub fn of(
        target: &DiffTarget,
        ctx: &RepoContext,
        summary: &ReviewProgressSummary,
        entries: &[ReviewedFileEntry],
    ) -> Self {
        let marked = entries.iter().filter(|e| e.shown_reviewed);
        Self {
            part: scope_note(target, ctx, summary),
            total_files: summary.total_files,
            reviewed_files: summary.reviewed_files,
            stale_files: summary.stale_files,
            flagged_files: summary.flagged_files,
            reviewed_in_this_part: marked.map(|e| e.stat.path.clone()).collect(),
        }
    }

    fn counted(files: &[(&FileChangeStat, DerivedStatus)]) -> Self {
        let count = |status| files.iter().filter(|(_, s)| *s == status).count();
        Self {
            total_files: files.len(),
            reviewed_files: count(DerivedStatus::Reviewed),
            stale_files: count(DerivedStatus::Stale),
            flagged_files: count(DerivedStatus::Flagged),
            ..Self::default()
        }
    }
}

/// Where the times of a Markdown export are written for: the user's local time, or a fixed
/// offset (tests).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExportTimeZone {
    #[default]
    Local,
    Fixed(FixedOffset),
}

impl ExportTimeZone {
    /// `at` as the export writes it: "2026-12-03 14:05".
    fn stamp(self, at: DateTime<Utc>) -> String {
        match self {
            Self::Local => comment_time::stamp(at, &Local),
            Self::Fixed(offset) => comment_time::stamp(at, &offset),
        }
    }
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Markdown,
            include_resolved: false,
            include_file_summary: true,
            labels: LabelSet::system(),
            time_zone: ExportTimeZone::Local,
            progress: None,
        }
    }
}

/// File status summary passed to the exporter.
#[derive(Clone, Debug, Serialize)]
pub struct ExportFileSummary {
    pub path: String,
    /// The one-letter change kind, as the navigator shows it (`S` is a submodule pointer).
    pub kind: &'static str,
    pub additions: usize,
    pub deletions: usize,
    pub status: DerivedStatus,
    /// The submodule pointer change at this path, with full commit ids, if there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submodule: Option<SubmoduleChange>,
}

/// The review's pull request as the JSON export names it.
#[derive(Serialize)]
struct ExportPullRequest<'a> {
    number: u64,
    url: &'a str,
    title: &'a str,
    state: &'a str,
}

#[derive(Serialize)]
struct JsonExportPayload<'a> {
    branch: &'a str,
    base_ref: &'a str,
    head_oid: Option<&'a str>,
    merge_base_oid: Option<&'a str>,
    pull_request: Option<ExportPullRequest<'a>>,
    /// The issue the review belongs to, with its link and where it came from.
    primary_issue: Option<&'a PrimaryIssue>,
    /// Every issue reference found, each with its link and its sources.
    references: &'a [IssueReference],
    progress: ExportProgress,
    files: Vec<ExportFileSummary>,
    comments: Vec<&'a ReviewComment>,
}

/// Renders a structured review export in Markdown, AI-prompt, or JSON format. `external` is
/// the review's cached context: its pull request, its issue references and their links.
pub fn render_export(
    ctx: &RepoContext,
    files: &[(&FileChangeStat, DerivedStatus)],
    comments: &[ReviewComment],
    external: &ExternalReviewContext,
    opts: &ExportOptions,
) -> Result<String> {
    let mut filtered_comments: Vec<&ReviewComment> = comments
        .iter()
        .filter(|c| opts.include_resolved || c.state != CommentState::Resolved)
        .collect();

    // The system labels first in their order (blocker -> change -> question -> nit), then other
    // labels by name, then path/line.
    filtered_comments.sort_by(|a, b| {
        label_order(&a.label, &b.label)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.start_line.cmp(&b.start_line))
            .then_with(|| a.id.cmp(&b.id))
    });

    let progress = opts.progress.clone();
    let progress = progress.unwrap_or_else(|| ExportProgress::counted(files));
    match opts.format {
        ExportFormat::Json => {
            let file_summaries: Vec<ExportFileSummary> = files
                .iter()
                .map(|(f, status)| ExportFileSummary {
                    path: f.path.clone(),
                    kind: f.kind.badge(),
                    additions: f.additions,
                    deletions: f.deletions,
                    status: *status,
                    submodule: f.submodule.clone(),
                })
                .collect();
            let payload = JsonExportPayload {
                // The branch reviewed: for a pull request, its head branch.
                branch: review_branch(ctx, external.pull_request.as_ref()),
                base_ref: &ctx.base_ref,
                head_oid: ctx.head_oid.as_deref(),
                merge_base_oid: ctx.merge_base_oid.as_deref(),
                pull_request: external.pull_request.as_ref().map(|pr| ExportPullRequest {
                    number: pr.number,
                    url: &pr.url,
                    title: &pr.title,
                    state: &pr.state,
                }),
                primary_issue: external.primary_issue.as_ref(),
                references: &external.references,
                progress,
                files: file_summaries,
                comments: filtered_comments,
            };
            Ok(serde_json::to_string_pretty(&payload)?)
        }
        ExportFormat::Markdown => Ok(render_markdown(
            ctx,
            files,
            &filtered_comments,
            external,
            opts,
            &progress,
            false,
        )),
        ExportFormat::AiPrompt => Ok(render_markdown(
            ctx,
            files,
            &filtered_comments,
            external,
            opts,
            &progress,
            true,
        )),
    }
}

/// Writes an export to the file the reviewer chose, and says so or why not. Never into the
/// repository: neither its Git directory nor a working tree of it, this one or another.
pub fn save_outside_repository(git: &GitRepository, path: &Path, words: &str) -> String {
    match is_in_repository(git, path) {
        Ok(false) => match std::fs::write(path, words) {
            Ok(()) => format!("Saved {}.", path.display()),
            Err(e) => format!("Not saved: {e}"),
        },
        Ok(true) => "Not saved: GlintDiff changes nothing in the repository. Choose a folder \
                     outside it."
            .to_string(),
        Err(e) => format!("Not saved: {e}"),
    }
}

fn is_in_repository(git: &GitRepository, path: &Path) -> Result<bool> {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    // The file itself can be a link into the repository, or not be there yet. A link to a file
    // that is not there could lead anywhere.
    if path.is_symlink() && !path.exists() {
        return Ok(true);
    }
    let at: PathBuf = match (path.canonicalize(), path.parent()) {
        (Ok(file), _) => file,
        (Err(_), Some(folder)) => real(folder),
        (Err(_), None) => path.to_path_buf(),
    };
    let mut folders = crate::refs::worktree_folders(git)?;
    folders.push(git.workdir().to_path_buf());
    folders.push(git.git_common_dir().to_path_buf());
    Ok(folders.iter().any(|folder| at.starts_with(real(folder))))
}

/// `[key](url)`, or the bare key when it has no link.
pub fn markdown_reference(key: &str, url: Option<&str>) -> String {
    match url {
        Some(url) => format!("[{key}]({url})"),
        None => key.to_string(),
    }
}

/// The pull request and issue lines of a Markdown export: each reference as a link, with the
/// title and state when they were fetched and the source the key came from.
fn reference_lines(external: &ExternalReviewContext) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(pr) = &external.pull_request {
        lines.push(format!(
            "- **Pull request:** {} {} [{}]",
            markdown_reference(&format!("#{}", pr.number), Some(&pr.url)),
            external.links.linkify_markdown(&pr.title),
            pr.state
        ));
    }
    let details = |key: &str| match external.issue(key) {
        Some(issue) => format!(" {} [{}]", issue.title, issue.state.label()),
        None => String::new(),
    };
    if let Some(primary) = &external.primary_issue {
        lines.push(format!(
            "- **Issue:** {}{} ({})",
            markdown_reference(&primary.key, primary.url.as_deref()),
            details(&primary.key),
            primary.origin_label()
        ));
    }
    let related: Vec<String> = external
        .related_references()
        .map(|r| {
            format!(
                "{}{} ({})",
                markdown_reference(&r.key, r.url.as_deref()),
                details(&r.key),
                r.sources_label()
            )
        })
        .collect();
    if !related.is_empty() {
        lines.push(format!("- **Related:** {}", related.join(", ")));
    }
    lines
}

fn render_markdown(
    ctx: &RepoContext,
    files: &[(&FileChangeStat, DerivedStatus)],
    comments: &[&ReviewComment],
    external: &ExternalReviewContext,
    opts: &ExportOptions,
    progress: &ExportProgress,
    ai_prompt: bool,
) -> String {
    let mut out = String::new();

    if ai_prompt {
        out.push_str("# Code Review Feedback to Address\n\n");
        out.push_str(&format!(
            "Please address the following review feedback on {} (base `{}`).\n",
            review_phrase(ctx),
            ctx.base_ref
        ));
        out.push_str(
            "Prioritize `blocker` items first, then `change`, `question`, and `nit`. \
             Keep edits focused on the referenced anchors and preserve existing behavior.\n\n",
        );
        let lines = reference_lines(external);
        if !lines.is_empty() {
            out.push_str(&lines.join("\n"));
            out.push_str("\n\n");
        }
    } else {
        let title = if PullRequestKey::from_review_name(&ctx.branch_name).is_some() {
            ctx.branch_name.as_str()
        } else {
            review_title(ctx, external.pull_request.as_ref())
        };
        out.push_str(&format!("# GlintDiff Review — `{title}`\n\n"));
        out.push_str(&format!("- **Base:** `{}`\n", ctx.base_ref));
        if let Some(mb) = &ctx.merge_base_oid {
            out.push_str(&format!("- **Merge-base:** `{}`\n", short_oid(mb)));
        }
        if let Some(head) = &ctx.head_oid {
            out.push_str(&format!("- **HEAD:** `{}`\n", short_oid(head)));
        }
        for line in reference_lines(external) {
            out.push_str(&line);
            out.push('\n');
        }
        out.push('\n');
    }

    if opts.include_file_summary {
        let total_add: usize = files.iter().map(|(f, _)| f.additions).sum();
        let total_del: usize = files.iter().map(|(f, _)| f.deletions).sum();
        let ExportProgress {
            total_files,
            reviewed_files,
            stale_files,
            flagged_files,
            ..
        } = progress;

        out.push_str("## Summary\n\n");
        if let Some(part) = &progress.part {
            out.push_str(&format!("- **Part:** {part}\n"));
        }
        out.push_str(&format!(
            "- **Files:** {} (+{total_add} / -{total_del})\n\
             - **Progress:** {reviewed_files}/{total_files} reviewed · {stale_files} stale · \
             {flagged_files} flagged\n",
            files.len()
        ));
        if !progress.reviewed_in_this_part.is_empty() {
            let names = progress.reviewed_in_this_part.iter();
            let names: Vec<String> = names.map(|path| format!("`{path}`")).collect();
            out.push_str(&format!(
                "- **Reviewed in this part only:** {}\n",
                names.join(", ")
            ));
        }
        out.push_str(&format!("- **Notes:** {}\n\n", comments.len()));

        let attention: Vec<&(&FileChangeStat, DerivedStatus)> = files
            .iter()
            .filter(|(f, s)| {
                s.is_attention_needed() && !progress.reviewed_in_this_part.contains(&f.path)
            })
            .collect();
        if !attention.is_empty() {
            out.push_str("### Files Needing Attention\n\n");
            for (f, st) in attention {
                out.push_str(&format!(
                    "- `{}` [{}] ({})\n",
                    f.path,
                    status_label(*st),
                    change_label(f)
                ));
            }
            out.push('\n');
        }

        // A pointer that moved changes no line, so the counts above say nothing about it.
        let submodules: Vec<&(&FileChangeStat, DerivedStatus)> = files
            .iter()
            .filter(|(f, _)| f.submodule.is_some())
            .collect();
        if !submodules.is_empty() {
            out.push_str("### Submodules\n\n");
            for (f, st) in submodules {
                out.push_str(&format!(
                    "- `{}` [{}] ({})\n",
                    f.path,
                    status_label(*st),
                    change_label(f)
                ));
            }
            out.push('\n');
        }
    }

    if comments.is_empty() {
        out.push_str("## Review Comments\n\n_No open review comments._\n");
        return out;
    }

    out.push_str("## Review Comments\n\n");

    // Group comments by path (branch-level comments first under `(branch)`).
    let mut by_path: BTreeMap<String, Vec<&ReviewComment>> = BTreeMap::new();
    for c in comments {
        let key = c.path.clone().unwrap_or_else(|| "(branch)".to_string());
        by_path.entry(key).or_default().push(*c);
    }

    for (path, group) in by_path {
        out.push_str(&format!("### `{path}`\n\n"));
        for c in group {
            let loc = format_location(c);
            // A plain `comment` has no prefix, and its line starts at the state.
            let prefix = opts.labels.prefix(&c.label, c.blocking);
            let label = if prefix.is_empty() {
                String::new()
            } else {
                format!("**{prefix}** ")
            };
            out.push_str(&format!(
                "- {label}({}) {} — {}\n",
                c.state.as_str(),
                loc,
                external.links.linkify_markdown(&c.body)
            ));
            // The AI prompt is about what to do, not when it was said.
            if !ai_prompt {
                let mut written = format!("  - Written {}", opts.time_zone.stamp(c.created_at));
                if let Some(edited) = c.edited_at {
                    written.push_str(&format!(" · edited {}", opts.time_zone.stamp(edited)));
                }
                out.push_str(&written);
                out.push('\n');
            }
            if let Some(hash) = &c.hunk_hash {
                out.push_str(&format!("  - Hunk hash: `{}`\n", short_oid(hash)));
            }
            if let Some(snippet) = &c.snippet
                && !snippet.trim().is_empty()
            {
                out.push_str("  ```diff\n");
                for line in snippet.lines().take(12) {
                    out.push_str("  ");
                    out.push_str(line);
                    out.push('\n');
                }
                out.push_str("  ```\n");
            }
            for reply in &c.replies {
                let when = if ai_prompt {
                    String::new()
                } else {
                    format!(", {}", opts.time_zone.stamp(reply.created_at))
                };
                out.push_str(&format!(
                    "  - Reply ({} / {}{when}): {}\n",
                    reply.author_kind.as_str(),
                    reply.author_name,
                    external.links.linkify_markdown(&reply.body)
                ));
            }
        }
        out.push('\n');
    }

    out
}

/// What changed in a row, for a list: its line counts, the pointer change of a submodule,
/// or both for a file that shares its path with one.
fn change_label(f: &FileChangeStat) -> String {
    let lines = format!("+{} / -{}", f.additions, f.deletions);
    match f.submodule_summary() {
        Some(pointer) if f.is_submodule() => pointer,
        Some(pointer) => format!("{lines}, {pointer}"),
        None => lines,
    }
}

fn format_location(c: &ReviewComment) -> String {
    match c.anchor_kind {
        AnchorKind::Branch => "branch-level".to_string(),
        AnchorKind::File => "file-level".to_string(),
        AnchorKind::Hunk => match c.start_line {
            Some(l) => format!("hunk @ L{l}"),
            None => "hunk".to_string(),
        },
        AnchorKind::Line => match c.start_line {
            Some(l) => format!("L{l} ({})", c.side.as_str()),
            None => "line".to_string(),
        },
        AnchorKind::Range => match (c.start_line, c.end_line) {
            (Some(s), Some(e)) => format!("L{s}-L{e} ({})", c.side.as_str()),
            (Some(s), None) => format!("L{s} ({})", c.side.as_str()),
            _ => "range".to_string(),
        },
    }
}

fn status_label(status: DerivedStatus) -> &'static str {
    match status {
        DerivedStatus::Unreviewed => "unreviewed",
        DerivedStatus::Reviewed => "reviewed",
        DerivedStatus::Stale => "stale",
        DerivedStatus::Flagged => "flagged",
        DerivedStatus::Question => "question",
    }
}

fn short_oid(oid: &str) -> &str {
    &oid[..oid.len().min(10)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{AuthorKind, CommentReply, DiffSide};
    use std::path::PathBuf;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn context() -> RepoContext {
        RepoContext {
            workdir: PathBuf::from("/repo"),
            git_dir: PathBuf::from("/repo/.git"),
            git_common_dir: PathBuf::from("/repo/.git"),
            branch_name: "feature/proj-1234-times".into(),
            head_branch: None,
            head_oid: None,
            base_ref: "main".into(),
            base_oid: None,
            merge_base_oid: None,
            on_base_branch: false,
            commits: Vec::new(),
            commits_cut: false,
            part: crate::review_scope::ResolvedPart::All,
        }
    }

    fn comments() -> Vec<ReviewComment> {
        let comment = |id: i64, edited_at: Option<DateTime<Utc>>| ReviewComment {
            id,
            session_id: 1,
            path: Some("src/lib.rs".into()),
            anchor_kind: AnchorKind::Line,
            side: DiffSide::New,
            start_line: Some(id as u32),
            end_line: Some(id as u32),
            hunk_hash: None,
            label: "nit".into(),
            blocking: false,
            state: CommentState::Open,
            body: format!("body {id}"),
            snippet: None,
            github_comment_id: None,
            created_at: at("2026-12-03T13:05:00Z"),
            updated_at: at("2026-12-03T13:05:00Z"),
            edited_at,
            fold: Default::default(),
            replies: Vec::new(),
        };
        let mut edited = comment(2, Some(at("2026-12-04T08:12:00Z")));
        edited.replies.push(CommentReply {
            id: 1,
            comment_id: 2,
            author_kind: AuthorKind::Agent,
            author_name: "assistant".into(),
            body: "Done.".into(),
            created_at: at("2026-12-04T09:00:00Z"),
        });
        vec![comment(1, None), edited]
    }

    fn export(format: ExportFormat) -> String {
        let opts = ExportOptions {
            format,
            time_zone: ExportTimeZone::Fixed(FixedOffset::east_opt(3600).unwrap()),
            ..ExportOptions::default()
        };
        render_export(
            &context(),
            &[],
            &comments(),
            &ExternalReviewContext::default(),
            &opts,
        )
        .unwrap()
    }

    #[test]
    fn markdown_says_when_a_comment_was_written_and_edited_in_local_time() {
        let text = export(ExportFormat::Markdown);
        assert!(
            text.contains("— body 1\n  - Written 2026-12-03 14:05\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "— body 2\n  - Written 2026-12-03 14:05 · edited 2026-12-04 09:12\n\
                 \x20 - Reply (agent / assistant, 2026-12-04 10:00): Done.\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn the_ai_prompt_has_no_times() {
        let text = export(ExportFormat::AiPrompt);
        assert!(!text.contains("Written"), "{text}");
        assert!(!text.contains("2026-12"), "{text}");
        assert!(
            text.contains("  - Reply (agent / assistant): Done.\n"),
            "{text}"
        );
    }

    #[test]
    fn json_has_iso_8601_times_and_no_edit_time_for_an_unedited_comment() {
        let json: serde_json::Value = serde_json::from_str(&export(ExportFormat::Json)).unwrap();
        let comments = json["comments"].as_array().unwrap();
        assert_eq!(comments[0]["created_at"], "2026-12-03T13:05:00Z");
        assert!(comments[0]["edited_at"].is_null());
        assert_eq!(comments[1]["edited_at"], "2026-12-04T08:12:00Z");
        assert_eq!(
            comments[1]["replies"][0]["created_at"],
            "2026-12-04T09:00:00Z"
        );
    }
}
