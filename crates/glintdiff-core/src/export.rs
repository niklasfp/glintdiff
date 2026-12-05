//! Structured Markdown, AI-prompt, and JSON exporters for review notes & branch status.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::comment_labels::{LabelSet, label_order};
use crate::error::Result;
use crate::git::{FileChangeStat, RepoContext, SubmoduleChange};
use crate::providers::ExternalReviewContext;
use crate::pull_request::{review_branch, review_phrase};
use crate::references::{IssueReference, PrimaryIssue};
use crate::store::{AnchorKind, CommentState, DerivedStatus, ReviewComment};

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
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Markdown,
            include_resolved: false,
            include_file_summary: true,
            labels: LabelSet::system(),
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
            false,
        )),
        ExportFormat::AiPrompt => Ok(render_markdown(
            ctx,
            files,
            &filtered_comments,
            external,
            opts,
            true,
        )),
    }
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
        Some(issue) => format!(" {} [{}]", issue.title, issue.status),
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
        out.push_str(&format!("# GlintDiff Review — `{}`\n\n", ctx.branch_name));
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
        let total = files.len();
        let reviewed = files
            .iter()
            .filter(|(_, s)| *s == DerivedStatus::Reviewed)
            .count();
        let stale = files
            .iter()
            .filter(|(_, s)| *s == DerivedStatus::Stale)
            .count();
        let flagged = files
            .iter()
            .filter(|(_, s)| *s == DerivedStatus::Flagged)
            .count();
        let total_add: usize = files.iter().map(|(f, _)| f.additions).sum();
        let total_del: usize = files.iter().map(|(f, _)| f.deletions).sum();

        out.push_str("## Summary\n\n");
        out.push_str(&format!(
            "- **Files:** {total} (+{total_add} / -{total_del})\n\
             - **Progress:** {reviewed}/{total} reviewed · {stale} stale · {flagged} flagged\n\
             - **Notes:** {}\n\n",
            comments.len()
        ));

        let attention: Vec<&(&FileChangeStat, DerivedStatus)> = files
            .iter()
            .filter(|(_, s)| s.is_attention_needed())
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
            out.push_str(&format!(
                "- **{}** ({}) {} — {}\n",
                opts.labels.prefix(&c.label, c.blocking),
                c.state.as_str(),
                loc,
                external.links.linkify_markdown(&c.body)
            ));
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
                out.push_str(&format!(
                    "  - Reply ({} / {}): {}\n",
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

/// Counts how many comments match each tag (for quick CLI/UI summaries).
pub fn tag_counts(comments: &[ReviewComment]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for c in comments {
        if c.state != CommentState::Resolved {
            *counts.entry(c.label.clone()).or_insert(0) += 1;
        }
    }
    counts
}
