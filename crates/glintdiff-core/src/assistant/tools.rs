//! Review-scoped tool surface shared by the in-app assistant and the `glintdiff mcp` server.
//!
//! Every tool is read-only on Git and the working tree. The only writes are local review
//! handoff records in `.git/glintdiff.db`: draft comment proposals, replies, and marking a
//! comment `Addressed`. Resolving comments and publishing to a PR host are never exposed.

use std::cell::OnceCell;
use std::collections::HashSet;

use serde_json::{Value, json};

use crate::comment_labels::{
    DEFAULT_LABEL, LabelSet, SystemLabel, label_name_problem, parse_label_prefix,
};
use crate::config::AppConfig;
use crate::diff::{DiffHunk, DiffLineKind, DiffOptions, FileDiff};
use crate::git::{DiffTarget, FileChangeStat, SubmoduleChange};
use crate::issue_links::IssueLinksConfig;
use crate::pull_request::{review_branch, without_pull_request};
use crate::review_scope::scope_note;
use crate::store::{AnchorKind, AuthorKind, CommentState, DerivedStatus, DiffSide, NewComment};
use crate::{FocusedFileView, ReviewWorkspace, ReviewedFileEntry};

/// Upper bound for one tool result, so a single call cannot flood the model's context.
pub const MAX_TOOL_OUTPUT_CHARS: usize = 30_000;

/// Longest line returned verbatim; longer lines are cut with a marker.
const MAX_LINE_CHARS: usize = 400;

/// Most lines returned by one `read_repo_file` call.
const MAX_READ_LINES: u32 = 400;

/// Lines returned by `read_repo_file` when no end line is given.
const DEFAULT_READ_LINES: u32 = 200;

/// Most context lines around a hunk that a tool call may request.
const MAX_TOOL_CONTEXT_LINES: usize = 20;

/// Longest draft comment or reply body accepted from an agent.
const MAX_COMMENT_CHARS: usize = 4_000;

/// Definition of one tool offered to a model or MCP client.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
}

/// The tool definitions exposed to assistants and MCP clients, in a stable order, for the four
/// system labels. The names and order never depend on the labels.
pub fn review_tool_specs() -> Vec<ToolSpec> {
    review_tool_specs_for(&LabelSet::system())
}

/// What the `label` argument of `propose_review_comment` says: the labels of `labels`, which
/// of them block, and that another word is kept as a label of its own.
fn label_description(labels: &LabelSet) -> String {
    let names: Vec<String> = labels
        .choices()
        .map(|c| {
            if c.blocking {
                format!("{} (blocking)", c.name)
            } else {
                c.name.to_string()
            }
        })
        .collect();
    format!(
        "The comment's label (default {DEFAULT_LABEL}). The reviewer's labels: {}. Another lowercase word (a-z, then a-z, 0-9 or '-', at most 24 characters) is kept as a label of its own.",
        names.join(", ")
    )
}

/// [`review_tool_specs`] with the labels of `labels` listed where a tool takes one.
pub fn review_tool_specs_for(labels: &LabelSet) -> Vec<ToolSpec> {
    let path_prop = json!({
        "type": "string",
        "description": "Repo-relative file path, e.g. src/lib.rs"
    });
    vec![
        ToolSpec {
            name: "get_review_summary",
            description: "Returns the branch under review: base ref, diff mode, every changed file with its triage bucket, review status and line counts (a changed submodule pointer is a row of kind S with its old and new commit ids), plus comment and proposal counts, the review's primary issue (key, link, where it was found) and every issue reference found. Call this first to see what changed before reading individual diffs.",
            input_schema: json!({ "type": "object", "properties": {} }),
        },
        ToolSpec {
            name: "get_file_diff",
            description: "Returns the diff hunks of one changed file as numbered lines (old line, new line, +/- marker), with each hunk's index, hash and review status. Use it to read what changed in a file; large diffs are cut off, so fetch single hunks with get_hunk when that happens. For a submodule pointer it returns the old and new commit ids; the submodule's own commits and files are not available.",
            input_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": path_prop,
                    "context_lines": {
                        "type": "integer",
                        "description": "Unchanged lines shown around each hunk (0-20, default 3)"
                    }
                }
            }),
        },
        ToolSpec {
            name: "get_hunk",
            description: "Returns a single diff hunk of a changed file, selected by hunk_index or hunk_hash, optionally with more surrounding context. Use it to look closely at one change.",
            input_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": path_prop,
                    "hunk_index": { "type": "integer", "description": "0-based hunk index from get_file_diff" },
                    "hunk_hash": { "type": "string", "description": "Hunk hash (or a unique prefix) from get_file_diff" },
                    "context_lines": {
                        "type": "integer",
                        "description": "Unchanged lines shown around the hunk (0-20, default 3)"
                    }
                }
            }),
        },
        ToolSpec {
            name: "read_repo_file",
            description: "Reads a line range of any tracked or non-ignored repository file, changed or not. Use it to see code that a diff calls into or that surrounds a change. At most 400 lines per call.",
            input_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": path_prop,
                    "start_line": { "type": "integer", "description": "First line to return, 1-based (default 1)" },
                    "end_line": { "type": "integer", "description": "Last line to return (default start_line + 199)" },
                    "source": {
                        "type": "string",
                        "enum": ["working_tree", "head", "base"],
                        "description": "Which version to read: the version under review (default), the HEAD commit, or the base the diff is computed against"
                    }
                }
            }),
        },
        ToolSpec {
            name: "get_ast_symbols",
            description: "Lists the functions, types and other symbols of a file with their line ranges, and which of them were added, modified or removed by the change. Use it to orient in a large file before reading it.",
            input_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": { "path": path_prop }
            }),
        },
        ToolSpec {
            name: "list_open_comments",
            description: "Lists open and addressed review comments with file paths, line ranges, snippets, and hunk hashes.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "include_addressed": { "type": "boolean", "default": true },
                    "path": { "type": "string", "description": "Optional repo-relative file path filter" }
                }
            }),
        },
        ToolSpec {
            name: "propose_review_comment",
            description: "Suggests an inline review comment as a draft. The reviewer decides whether to keep it; nothing is published. Use it when you find a concrete problem worth raising on a specific file or line.",
            input_schema: json!({
                "type": "object",
                "required": ["path", "body"],
                "properties": {
                    "path": path_prop,
                    "line": { "type": "integer", "description": "1-based line the comment is about; omit for a file-level comment" },
                    "end_line": { "type": "integer", "description": "Last line when the comment covers a range" },
                    "side": {
                        "type": "string",
                        "enum": ["new", "old"],
                        "description": "Whether line numbers refer to the new version (default) or the old one"
                    },
                    "label": {
                        "type": "string",
                        "description": label_description(labels)
                    },
                    "blocking": {
                        "type": "boolean",
                        "description": "Whether the comment blocks the pull request; by default its label decides"
                    },
                    "tag": {
                        "type": "string",
                        "enum": ["blocker", "change", "question", "nit"],
                        "description": "Older name of label, for the four built-in labels only; label wins when both are given"
                    },
                    "body": { "type": "string", "description": "The comment text" }
                }
            }),
        },
        ToolSpec {
            name: "reply_to_comment",
            description: "Posts a coding-agent reply on a review comment.",
            input_schema: json!({
                "type": "object",
                "required": ["comment_id", "body"],
                "properties": {
                    "comment_id": { "type": "integer" },
                    "author_name": { "type": "string" },
                    "body": { "type": "string" }
                }
            }),
        },
        ToolSpec {
            name: "mark_comment_addressed",
            description: "Marks a review comment as Addressed after code changes (never Resolved; resolution is human-owned).",
            input_schema: json!({
                "type": "object",
                "required": ["comment_id"],
                "properties": {
                    "comment_id": { "type": "integer" },
                    "reply": { "type": "string" },
                    "author_name": { "type": "string" }
                }
            }),
        },
        ToolSpec {
            name: "get_pr_and_issue_context",
            description: "Returns the cached pull request (title, description, CI checks, review threads with whether each is resolved or outdated and the line it was written on, review summaries and conversation comments), the review's primary issue with its link and the source it was found in (branch name, pull request, commits, or pinned by the reviewer), every other issue reference with its link, and the fetched issues with acceptance criteria and linked documents. Use it to check a change against its stated requirements. Reads the local cache only.",
            input_schema: json!({ "type": "object", "properties": {} }),
        },
    ]
}

/// One-line description of a tool call for transcripts, e.g. `get_file_diff src/lib.rs`.
pub fn describe_tool_call(name: &str, args: &Value) -> String {
    let mut out = name.to_string();
    if let Some(path) = args.get("path").and_then(Value::as_str) {
        out.push(' ');
        out.push_str(path);
        let line = args
            .get("line")
            .or_else(|| args.get("start_line"))
            .and_then(Value::as_u64);
        if let Some(line) = line {
            out.push_str(&format!(":{line}"));
        }
        if let Some(index) = args.get("hunk_index").and_then(Value::as_u64) {
            out.push_str(&format!(" hunk {index}"));
        }
    } else if let Some(id) = args.get("comment_id").and_then(Value::as_i64) {
        out.push_str(&format!(" #{id}"));
    }
    out
}

/// What the review tools take from the reviewer's settings.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSettings {
    /// The comment labels: what the comment tools list, and what a proposal without a
    /// `blocking` argument blocks by default.
    pub labels: LabelSet,
    /// The link patterns for all repositories, and whether the host's count.
    pub links: IssueLinksConfig,
}

impl Default for ToolSettings {
    fn default() -> Self {
        Self {
            labels: LabelSet::system(),
            links: IssueLinksConfig::default(),
        }
    }
}

impl ToolSettings {
    pub fn of(config: &AppConfig) -> Self {
        Self {
            labels: config.comments.labels(),
            links: config.issue_links.clone(),
        }
    }
}

/// Executes review tools against one [`ReviewWorkspace`], caching the changed-file list for
/// the lifetime of the value (one assistant turn or one MCP request).
pub struct ReviewTools<'a> {
    ws: &'a ReviewWorkspace,
    agent_name: String,
    entries: OnceCell<Vec<ReviewedFileEntry>>,
    repo_files: OnceCell<HashSet<String>>,
    settings: ToolSettings,
}

impl<'a> ReviewTools<'a> {
    /// `agent_name` attributes proposals and replies when a call does not name its author.
    pub fn new(ws: &'a ReviewWorkspace, agent_name: impl Into<String>) -> Self {
        Self {
            ws,
            agent_name: agent_name.into(),
            entries: OnceCell::new(),
            repo_files: OnceCell::new(),
            settings: ToolSettings::default(),
        }
    }

    /// What the reviewer's settings say. Without them, the tools go by the defaults: the five
    /// system labels and no link patterns for all repositories.
    pub fn with_settings(mut self, settings: ToolSettings) -> Self {
        self.settings = settings;
        self
    }

    /// The tool definitions, with the reviewer's labels.
    pub fn specs(&self) -> Vec<ToolSpec> {
        review_tool_specs_for(&self.settings.labels)
    }

    /// Runs the named tool. `Ok` holds the result text (JSON or a rendered diff); `Err` holds a
    /// message meant to be shown to the model as a failed tool result.
    pub fn call(&self, name: &str, args: &Value) -> Result<String, String> {
        let output = match name {
            "get_review_summary" => self.review_summary(),
            "get_file_diff" => self.file_diff(args),
            "get_hunk" => self.hunk(args),
            "read_repo_file" => self.read_repo_file(args),
            "get_ast_symbols" => self.ast_symbols(args),
            "list_open_comments" => self.list_open_comments(args),
            "propose_review_comment" => self.propose_review_comment(args),
            "reply_to_comment" => self.reply_to_comment(args),
            "mark_comment_addressed" => self.mark_comment_addressed(args),
            "get_pr_and_issue_context" => self.pr_and_issue_context(),
            other => Err(format!("Unknown tool '{other}'")),
        }?;
        Ok(truncate_output(output))
    }

    fn entries(&self) -> Result<&[ReviewedFileEntry], String> {
        if self.entries.get().is_none() {
            let (entries, _) = self.ws.load_file_entries().map_err(|e| e.to_string())?;
            let _ = self.entries.set(entries);
        }
        Ok(self.entries.get().map(Vec::as_slice).unwrap_or(&[]))
    }

    fn changed_stat(&self, path: &str) -> Result<&FileChangeStat, String> {
        self.entries()?
            .iter()
            .find(|e| e.stat.path == path)
            .map(|e| &e.stat)
            .ok_or_else(|| {
                format!(
                    "'{path}' is not a changed file in this review. Call get_review_summary to \
                     list changed files, or read_repo_file for unchanged files."
                )
            })
    }

    /// The answer for a path that is a submodule pointer and nothing else, where a tool was
    /// asked for a file: there is none to read, here is the pointer change.
    fn submodule_only_note(&self, path: &str) -> Result<Option<String>, String> {
        Ok(self
            .entries()?
            .iter()
            .find(|e| e.stat.path == path && e.stat.is_submodule())
            .and_then(|e| submodule_note(&e.stat))
            .map(|note| format!("{path} is a submodule, not a file: {note}")))
    }

    fn focused(&self, path: &str, context_lines: usize) -> Result<FocusedFileView, String> {
        let stat = self.changed_stat(path)?;
        let opts = DiffOptions {
            context_lines,
            ..DiffOptions::default()
        };
        self.ws
            .load_focused_file(stat, &opts, false)
            .map_err(|e| e.to_string())
    }

    fn review_summary(&self) -> Result<String, String> {
        let ws = self.ws;
        let (entries, summary) = ws.load_file_entries().map_err(|e| e.to_string())?;
        let external = ws
            .load_cached_external_context(&self.settings.links)
            .unwrap_or_default();
        let pending_proposals = ws
            .store
            .list_comment_proposals(ws.session.id, true)
            .map(|p| p.len())
            .unwrap_or(0);
        let files: Vec<Value> = entries
            .iter()
            .map(ReviewedFileEntry::summary_json)
            .collect();
        to_pretty(&json!({
            // For a pull request review this is the pull request's head branch.
            "branch": review_branch(&ws.context, external.pull_request.as_ref()),
            "base_ref": ws.context.base_ref,
            "target": ws.target.label(),
            // Which part of the review the files are, when they are not all of it.
            "shown": scope_note(&ws.target, &ws.context, &summary),
            "total_files": summary.total_files,
            "reviewed_files": summary.reviewed_files,
            "stale_files": summary.stale_files,
            "flagged_files": summary.flagged_files,
            "open_comments": summary.open_comments,
            "addressed_comments": summary.addressed_comments,
            "pending_comment_proposals": pending_proposals,
            "additions": summary.total_additions,
            "deletions": summary.total_deletions,
            "files": files,
            "pull_request": external.pull_request.as_ref().map(compact_pull_request),
            "primary_issue": external.primary_issue,
            "references": external.references,
            "issue_keys": external.issue_keys,
            "issues": external.issues
        }))
    }

    fn file_diff(&self, args: &Value) -> Result<String, String> {
        let path = required_path(args)?;
        let view = self.focused(&path, context_arg(args)?)?;
        let mut out = diff_header(&view);
        if view.stat.is_submodule() {
            return Ok(out);
        }
        if let Some(note) = unavailable_note(&view.diff) {
            out.push_str(note);
            return Ok(out);
        }
        for (hunk, status) in view.diff.hunks.iter().zip(&view.hunk_statuses) {
            render_hunk(&mut out, hunk, *status);
        }
        if view.diff.hunks.is_empty() {
            out.push_str("(no textual changes)\n");
        }
        Ok(out)
    }

    fn hunk(&self, args: &Value) -> Result<String, String> {
        let path = required_path(args)?;
        let view = self.focused(&path, context_arg(args)?)?;
        if view.stat.is_submodule() {
            return Ok(diff_header(&view));
        }
        if let Some(note) = unavailable_note(&view.diff) {
            return Ok(format!("{}{note}", diff_header(&view)));
        }
        let index = if let Some(hash) = args.get("hunk_hash").and_then(Value::as_str) {
            let hash = hash.trim();
            let mut matches = view
                .diff
                .hunks
                .iter()
                .filter(|h| !hash.is_empty() && h.hunk_hash.starts_with(hash));
            match (matches.next(), matches.next()) {
                (Some(hunk), None) => hunk.index,
                (Some(_), Some(_)) => {
                    return Err(format!("hunk_hash '{hash}' matches more than one hunk"));
                }
                _ => return Err(format!("No hunk in '{path}' has hash '{hash}'")),
            }
        } else if let Some(index) = args.get("hunk_index").and_then(Value::as_u64) {
            index as usize
        } else {
            return Err("Provide 'hunk_index' or 'hunk_hash'".to_string());
        };
        let hunk = view.diff.hunks.get(index).ok_or_else(|| {
            format!(
                "'{path}' has {} hunk(s); hunk_index {index} is out of range",
                view.diff.hunks.len()
            )
        })?;
        let status = view
            .hunk_statuses
            .get(index)
            .copied()
            .unwrap_or(DerivedStatus::Unreviewed);
        let mut out = diff_header(&view);
        render_hunk(&mut out, hunk, status);
        Ok(out)
    }

    fn repo_files(&self) -> Result<&HashSet<String>, String> {
        if self.repo_files.get().is_none() {
            let files = self.ws.list_repo_files().map_err(|e| e.to_string())?;
            let _ = self.repo_files.set(files.into_iter().collect());
        }
        self.repo_files
            .get()
            .ok_or_else(|| "repository file list unavailable".to_string())
    }

    fn read_repo_file(&self, args: &Value) -> Result<String, String> {
        let path = required_path(args)?;
        let source = args
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("working_tree");
        let ws = self.ws;
        if let Some(note) = self.submodule_only_note(&path)? {
            return Ok(note);
        }

        let bytes = match source {
            "working_tree" => {
                // Only files visible to the review (tracked or non-ignored) may be read, so
                // ignored files such as local `.env` secrets never leave the machine.
                let visible = self.repo_files()?.contains(&path)
                    || self.entries()?.iter().any(|e| e.stat.path == path);
                if !visible {
                    return Err(format!(
                        "'{path}' is not a tracked or non-ignored file in this repository"
                    ));
                }
                ws.git
                    .read_snapshot_file(&ws.context, &ws.target, &path, DiffSide::New, false)
            }
            "head" => ws.git.read_snapshot_file(
                &ws.context,
                &DiffTarget::CommittedOnly,
                &path,
                DiffSide::New,
                false,
            ),
            "base" => {
                ws.git
                    .read_snapshot_file(&ws.context, &ws.target, &path, DiffSide::Old, false)
            }
            other => {
                return Err(format!(
                    "Unknown source '{other}'; use working_tree, head, or base"
                ));
            }
        }
        .map_err(|e| e.to_string())?;

        let Some((_, bytes, truncated)) = bytes else {
            return Err(format!("'{path}' does not exist in the {source} version"));
        };
        if truncated {
            return Ok(format!(
                "{path} ({source}) is larger than the 2 MiB per-file limit and was not loaded.\n"
            ));
        }
        if crate::git::is_binary_bytes(&bytes) {
            return Ok(format!("{path} ({source}) is a binary file.\n"));
        }

        let text = String::from_utf8_lossy(&bytes);
        let total = text.lines().count() as u32;
        let start = arg_u32(args, "start_line")?.unwrap_or(1).max(1);
        let requested_end = arg_u32(args, "end_line")?
            .unwrap_or(start.saturating_add(DEFAULT_READ_LINES - 1))
            .max(start);
        let end = requested_end
            .min(start.saturating_add(MAX_READ_LINES - 1))
            .min(total);

        let mut out = format!("{path} ({source}) lines {start}-{end} of {total}\n");
        if start > total {
            out.push_str("(start_line is past the end of the file)\n");
            return Ok(out);
        }
        for (idx, line) in text
            .lines()
            .enumerate()
            .skip(start as usize - 1)
            .take((end - start + 1) as usize)
        {
            out.push_str(&format!("{:>6}  {}\n", idx + 1, clip_line(line)));
        }
        if end < total {
            out.push_str(&format!(
                "({} more line(s); continue from start_line {})\n",
                total - end,
                end + 1
            ));
        }
        Ok(out)
    }

    fn ast_symbols(&self, args: &Value) -> Result<String, String> {
        let path = required_path(args)?;
        if let Some(note) = self.submodule_only_note(&path)? {
            return Ok(note);
        }
        let is_changed = self.entries()?.iter().any(|e| e.stat.path == path);
        if !is_changed && !self.repo_files()?.contains(&path) {
            return Err(format!(
                "'{path}' is not a tracked or non-ignored file in this repository"
            ));
        }
        let changed = if is_changed {
            self.focused(&path, 0)?.changed_symbols
        } else {
            Vec::new()
        };
        let source = self
            .ws
            .load_source_file(&path, false)
            .map_err(|e| e.to_string())?;
        // A file over the load limit was not read, which is not a file that is missing.
        if source.blob.bytes.is_none() && !source.blob.truncated && changed.is_empty() {
            return Err(format!("'{path}' does not exist in this repository"));
        }
        let symbols: Vec<Value> = source
            .symbols
            .iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "kind": s.kind.short_label(),
                    "start_line": s.start_line,
                    "end_line": s.end_line,
                    "container": s.container,
                    "signature": s.signature
                })
            })
            .collect();
        let changed: Vec<Value> = changed
            .iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "kind": s.kind.short_label(),
                    "change": s.change,
                    "old_line": s.old_line,
                    "new_line": s.new_line,
                    "container": s.container,
                    "signature": s.signature
                })
            })
            .collect();
        to_pretty(&json!({
            "path": path,
            "changed_symbols": changed,
            "symbols": symbols
        }))
    }

    fn list_open_comments(&self, args: &Value) -> Result<String, String> {
        let include_addressed = args
            .get("include_addressed")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let path_filter = args.get("path").and_then(Value::as_str);
        let comments = self
            .ws
            .store
            .list_comments(self.ws.session.id, path_filter)
            .map_err(|e| e.to_string())?;
        let filtered: Vec<_> = comments
            .into_iter()
            .filter(|c| match c.state {
                CommentState::Open => true,
                CommentState::Addressed => include_addressed,
                CommentState::Resolved => false,
            })
            .collect();
        to_pretty(&json!({ "comments": filtered }))
    }

    /// The label, blocking and body of a proposal. `label` wins over the older `tag`; without
    /// either, a label prefix at the start of the body (`nit: …`) is taken from it, as the
    /// composer does; without that, `change`. A label that is not configured is kept as
    /// written, like one a person types; a word that is not a label is refused.
    fn proposal_label(&self, args: &Value, body: String) -> Result<(String, bool, String), String> {
        let blocking_arg = match args.get("blocking") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return Err("blocking must be true or false".to_string()),
        };
        let named = match (args.get("label"), args.get("tag")) {
            (Some(label), _) if !label.is_null() => {
                let label = label
                    .as_str()
                    .ok_or_else(|| "label must be a string".to_string())?;
                if let Some(problem) = label_name_problem(label) {
                    return Err(format!("Invalid label '{label}': {problem}"));
                }
                Some(label.to_string())
            }
            (_, Some(tag)) if !tag.is_null() => {
                let tag = tag.as_str().unwrap_or_default();
                match SystemLabel::from_name(tag) {
                    Some(system) => Some(system.as_str().to_string()),
                    None => {
                        return Err(format!(
                            "Unknown tag '{tag}'; use blocker, change, question, or nit, or give a label instead"
                        ));
                    }
                }
            }
            _ => None,
        };
        let (label, prefix_blocking, body) = match named {
            // A body that starts with the label it was given would be written with it twice.
            Some(label) => match parse_label_prefix(&body) {
                Some(prefix) if prefix.label == label && !prefix.rest.trim().is_empty() => {
                    let rest = prefix.rest.to_string();
                    (label, prefix.blocking, rest)
                }
                _ => (label, None, body),
            },
            None => match parse_label_prefix(&body) {
                Some(prefix) if !prefix.rest.trim().is_empty() => (
                    prefix.label.to_string(),
                    prefix.blocking,
                    prefix.rest.to_string(),
                ),
                _ => (DEFAULT_LABEL.to_string(), None, body),
            },
        };
        let blocking = blocking_arg
            .or(prefix_blocking)
            .unwrap_or_else(|| self.settings.labels.default_blocking(&label));
        Ok((label, blocking, body))
    }

    fn propose_review_comment(&self, args: &Value) -> Result<String, String> {
        let path = required_path(args)?;
        // Only a file the review changes takes a comment, a draft included.
        self.changed_stat(&path)?;
        let body = required_text(args, "body")?;
        let side = match args.get("side").and_then(Value::as_str).unwrap_or("new") {
            "new" => DiffSide::New,
            "old" => DiffSide::Old,
            other => return Err(format!("Unknown side '{other}'; use new or old")),
        };
        let (label, blocking, body) = self.proposal_label(args, body)?;
        // A submodule pointer has no lines: a comment on it is about the row as a whole.
        let has_lines = !self
            .changed_stat(&path)
            .is_ok_and(FileChangeStat::is_submodule);
        let start_line = arg_u32(args, "line")?.filter(|l| *l > 0 && has_lines);
        let end_line = match (start_line, arg_u32(args, "end_line")?) {
            (Some(start), Some(end)) if end > start => Some(end),
            (Some(start), _) => Some(start),
            (None, _) => None,
        };

        // Nor does a line that is not the one of that number in the review: the draft would
        // be published somewhere else.
        if start_line.is_some()
            && let Some(refusal) = self.ws.context.part.new_line_comment_refusal(
                side,
                self.ws.context.head_oid.as_deref(),
                self.changed_stat(&path).ok(),
            )
        {
            return Err(refusal.to_string());
        }

        // Anchor the draft to its hunk when the line is part of the diff, so it follows the
        // code if lines shift and shows the line it refers to.
        let view = self.focused(&path, 3)?;
        let mut hunk_hash = None;
        let mut snippet = None;
        if let Some(line) = start_line {
            for hunk in &view.diff.hunks {
                let hit = hunk.lines.iter().find(|l| match side {
                    DiffSide::New => l.new_line == Some(line),
                    DiffSide::Old => l.old_line == Some(line),
                });
                if let Some(diff_line) = hit {
                    hunk_hash = Some(hunk.hunk_hash.clone());
                    let sign = match diff_line.kind {
                        DiffLineKind::Added => '+',
                        DiffLineKind::Deleted => '-',
                        DiffLineKind::Context => ' ',
                    };
                    snippet = Some(format!("{sign}{}", clip_line(&diff_line.content)));
                    break;
                }
            }
        }

        let anchor_kind = match (start_line, end_line) {
            (Some(start), Some(end)) if end > start => AnchorKind::Range,
            (Some(_), _) => AnchorKind::Line,
            _ => AnchorKind::File,
        };
        let proposal = self
            .ws
            .store
            .add_comment_proposal(
                &NewComment {
                    session_id: self.ws.session.id,
                    path: Some(path),
                    anchor_kind,
                    side,
                    start_line,
                    end_line,
                    hunk_hash,
                    label,
                    blocking,
                    body,
                    snippet,
                },
                &self.agent_name,
            )
            .map_err(|e| e.to_string())?;
        to_pretty(&json!({
            "proposal_id": proposal.id,
            "location": proposal.location(),
            "state": "pending",
            "note": "Saved as a draft. The reviewer decides whether to keep it."
        }))
    }

    fn reply_to_comment(&self, args: &Value) -> Result<String, String> {
        let comment_id = required_i64(args, "comment_id")?;
        let body = required_text(args, "body")?;
        let reply = self
            .ws
            .store
            .add_reply(comment_id, AuthorKind::Agent, self.author(args), &body)
            .map_err(|e| e.to_string())?;
        to_pretty(&json!({ "reply": reply }))
    }

    fn mark_comment_addressed(&self, args: &Value) -> Result<String, String> {
        let comment_id = required_i64(args, "comment_id")?;
        if let Some(reply_body) = args.get("reply").and_then(Value::as_str)
            && !reply_body.trim().is_empty()
        {
            self.ws
                .store
                .add_reply(
                    comment_id,
                    AuthorKind::Agent,
                    self.author(args),
                    &clip_chars(reply_body, MAX_COMMENT_CHARS),
                )
                .map_err(|e| e.to_string())?;
        }
        self.ws
            .store
            .mark_comment_addressed(comment_id)
            .map_err(|e| e.to_string())?;
        to_pretty(&json!({ "comment_id": comment_id, "state": "addressed" }))
    }

    fn pr_and_issue_context(&self) -> Result<String, String> {
        let external = self
            .ws
            .load_cached_external_context(&self.settings.links)
            .map_err(|e| e.to_string())?;
        let no_pull_request = without_pull_request(&self.ws.context, &self.ws.target);
        let note = no_pull_request.or_else(|| {
            let nothing = external.pull_request.is_none() && external.issues.is_empty();
            nothing.then(|| {
                "Nothing is cached yet. The reviewer can sync PR and issue data from the app."
                    .to_string()
            })
        });
        let discussion_note = external
            .pull_request
            .as_ref()
            .map(|pr| pr.discussion.notes().join(" "))
            .filter(|notes| !notes.is_empty());
        // The issues come before the pull request, whose discussion can be long: what does
        // not fit is the end of the discussion, never the acceptance criteria. The size is
        // measured on the answer as it is sent, so the cut is never in the middle of it.
        let answer = |keep: usize| {
            to_pretty(&json!({
                "note": note,
                "primary_issue": external.primary_issue,
                "references": external.references,
                "issue_keys": external.issue_keys,
                "issues": external.issues,
                "discussion_note": discussion_note,
                "pull_request": external
                    .pull_request
                    .as_ref()
                    .map(|pr| bounded_pull_request(pr, keep)),
            }))
        };
        let all = external
            .pull_request
            .as_ref()
            .map_or(0, |pr| pr.threads.len() + pr.discussion_entries().len());
        let whole = answer(all)?;
        if whole.len() <= MAX_ANSWER_CHARS {
            return Ok(whole);
        }
        // The most threads and entries that fit: `fits` always does or is none at all.
        let (mut fits, mut over) = (0, all);
        while over - fits > 1 {
            let mid = fits + (over - fits) / 2;
            if answer(mid)?.len() <= MAX_ANSWER_CHARS {
                fits = mid;
            } else {
                over = mid;
            }
        }
        answer(fits)
    }

    fn author<'b>(&'b self, args: &'b Value) -> &'b str {
        args.get("author_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.agent_name)
    }
}

/// The most characters of the context tool's answer as it is sent. Below
/// [`MAX_TOOL_OUTPUT_CHARS`], so the answer is never cut: what does not fit is the end of the
/// threads and the discussion, and a note counts it.
const MAX_ANSWER_CHARS: usize = MAX_TOOL_OUTPUT_CHARS - 1_000;
/// The most characters of one comment of a thread or the discussion in the context tool.
const MAX_DISCUSSION_COMMENT_CHARS: usize = 1_200;
/// The most comments of one thread in the context tool.
const MAX_THREAD_COMMENTS_SHOWN: usize = 8;
/// The most characters of the pull request description in the context tool.
const MAX_DESCRIPTION_CHARS: usize = 6_000;

/// A pull request as the review summary gives it: what it is and how much discussion it has,
/// not the discussion itself (`get_pr_and_issue_context` has that).
fn compact_pull_request(pr: &crate::providers::PullRequestInfo) -> Value {
    let known = !pr.discussion.resolved_unknown;
    let unresolved = known.then(|| pr.threads.iter().filter(|t| !t.is_resolved).count());
    let outdated = pr.threads.iter().filter(|t| t.is_outdated).count();
    json!({
        "number": pr.number,
        "url": pr.url,
        "title": pr.title,
        "state": pr.state,
        "base_ref": pr.base_ref,
        "head_ref": pr.head_ref,
        "checks": pr.checks.iter().map(|c| json!({
            "name": c.name,
            "status": c.status,
            "conclusion": c.conclusion,
        })).collect::<Vec<_>>(),
        "review_threads": pr.threads.len(),
        "unresolved_threads": unresolved,
        "outdated_threads": outdated,
        "review_summaries": pr.discussion.reviews.len(),
        "conversation_comments": pr.discussion.conversation.len(),
        "discussion_note": Some(pr.discussion.notes().join(" ")).filter(|n| !n.is_empty()),
    })
}

/// A pull request as the context tool gives it: its description, checks, and the first
/// `keep` of its threads and then its discussion entries, with a note of what was left out. A
/// thread's diff hunk is left out: the diff tools show the code.
fn bounded_pull_request(pr: &crate::providers::PullRequestInfo, keep: usize) -> Value {
    let comment = |c: &crate::providers::PrThreadComment| {
        json!({
            "author": c.author,
            "created_at": c.created_at,
            "body": clip_chars(&c.body, MAX_DISCUSSION_COMMENT_CHARS),
            "url": c.url,
        })
    };
    let mut budget = keep;
    let mut take = |value: Value| -> Option<Value> {
        budget = budget.checked_sub(1)?;
        Some(value)
    };
    let mut threads = Vec::new();
    let known = !pr.discussion.resolved_unknown;
    for t in &pr.threads {
        let shown = t.comments.len().min(MAX_THREAD_COMMENTS_SHOWN);
        let value = json!({
            "id": t.id,
            "path": t.path,
            "line": t.line,
            "original_line": t.original_line,
            "side": t.side,
            "is_resolved": known.then_some(t.is_resolved),
            "is_outdated": t.is_outdated,
            "comments": t.comments[..shown].iter().map(comment).collect::<Vec<_>>(),
            "more_comments": t
                .total_comments
                .map_or(t.comments.len(), |n| n as usize)
                .saturating_sub(shown),
        });
        match take(value) {
            Some(v) => threads.push(v),
            None => break,
        }
    }
    let entries = pr.discussion_entries();
    let mut discussion = Vec::new();
    for entry in &entries {
        let value = json!({
            "author": entry.author(),
            "what": entry.phrase(),
            "at": entry.at(),
            "body": clip_chars(entry.body(), MAX_DISCUSSION_COMMENT_CHARS),
            "url": entry.url(),
        });
        match take(value) {
            Some(v) => discussion.push(v),
            None => break,
        }
    }
    let left_threads = pr.threads.len() - threads.len();
    let left_entries = entries.len() - discussion.len();
    let omitted = (left_threads > 0 || left_entries > 0).then(|| {
        format!(
            "{left_threads} more review threads and {left_entries} more review summaries or \
             conversation comments are not shown here, to keep this answer short."
        )
    });
    json!({
        "number": pr.number,
        "url": pr.url,
        "title": pr.title,
        "state": pr.state,
        "base_ref": pr.base_ref,
        "head_ref": pr.head_ref,
        "body": clip_chars(&pr.body, MAX_DESCRIPTION_CHARS),
        "checks": pr.checks,
        "omitted": omitted,
        "threads": threads,
        "discussion": discussion,
    })
}

fn to_pretty(value: &Value) -> Result<String, String> {
    serde_json::to_string_pretty(value).map_err(|e| e.to_string())
}

/// Validates a repo-relative path argument: no absolute paths and no parent traversal.
fn required_path(args: &Value) -> Result<String, String> {
    let raw = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing string 'path'".to_string())?;
    let normalized = raw.trim_start_matches("./").replace('\\', "/");
    let absolute = normalized.starts_with('/') || normalized.contains(':');
    if absolute || normalized.split('/').any(|seg| seg == "..") {
        return Err(format!(
            "'{raw}' is not a repo-relative path (no absolute paths or '..')"
        ));
    }
    Ok(normalized)
}

fn required_text(args: &Value, key: &str) -> Result<String, String> {
    let text = args
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing string '{key}'"))?;
    Ok(clip_chars(text, MAX_COMMENT_CHARS))
}

fn required_i64(args: &Value, key: &str) -> Result<i64, String> {
    args.get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("missing integer '{key}'"))
}

fn arg_u32(args: &Value, key: &str) -> Result<Option<u32>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| format!("'{key}' must be a non-negative integer")),
    }
}

fn context_arg(args: &Value) -> Result<usize, String> {
    Ok(arg_u32(args, "context_lines")?
        .map(|n| (n as usize).min(MAX_TOOL_CONTEXT_LINES))
        .unwrap_or(3))
}

fn diff_header(view: &FocusedFileView) -> String {
    let stat = &view.stat;
    let mut out = format!(
        "{} [{}] +{} -{} · file status: {}",
        stat.path,
        stat.kind.badge(),
        stat.additions,
        stat.deletions,
        status_label(view.file_status)
    );
    if let Some(old) = &stat.old_path
        && old != &stat.path
    {
        out.push_str(&format!(" · renamed from {old}"));
    }
    out.push_str(&format!(" · {} hunk(s)\n", view.diff.hunks.len()));
    if let Some(note) = submodule_note(stat) {
        out.push_str(&note);
    }
    out
}

/// What a tool says about the submodule pointer of a row, if it has one: the change with the
/// full commit ids, and for a row that is a pointer only, that there is nothing to read.
fn submodule_note(stat: &FileChangeStat) -> Option<String> {
    let change = stat.submodule.as_ref()?;
    let mut out = format!("{}\n", stat.submodule_summary()?);
    for (label, value) in change.detail_rows(&stat.path) {
        out.push_str(&format!("  {label}: {value}\n"));
    }
    if stat.is_submodule() {
        out.push_str(&format!(
            "(submodule pointer; no file and no textual diff. {})\n",
            SubmoduleChange::SCOPE_NOTE.join(" ")
        ));
    }
    Some(out)
}

fn unavailable_note(diff: &FileDiff) -> Option<&'static str> {
    if diff.is_binary {
        Some("(binary file; no textual diff)\n")
    } else if diff.truncated {
        Some("(file exceeds the 2 MiB per-file limit; the diff was not loaded)\n")
    } else {
        None
    }
}

fn render_hunk(out: &mut String, hunk: &DiffHunk, status: DerivedStatus) {
    out.push_str(&format!(
        "\nhunk {} · hash {} · {} · {}\n",
        hunk.index,
        &hunk.hunk_hash[..hunk.hunk_hash.len().min(12)],
        status_label(status),
        hunk.header
    ));
    for line in &hunk.lines {
        let sign = match line.kind {
            DiffLineKind::Added => '+',
            DiffLineKind::Deleted => '-',
            DiffLineKind::Context => ' ',
        };
        let num = |n: Option<u32>| n.map(|n| n.to_string()).unwrap_or_default();
        out.push_str(&format!(
            "{:>6} {:>6} {sign} {}\n",
            num(line.old_line),
            num(line.new_line),
            clip_line(&line.content)
        ));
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

fn clip_line(line: &str) -> String {
    let line = line.trim_end_matches(['\n', '\r']);
    if line.chars().count() <= MAX_LINE_CHARS {
        line.to_string()
    } else {
        let mut out: String = line.chars().take(MAX_LINE_CHARS).collect();
        out.push_str(" …[line cut]");
        out
    }
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect()
    }
}

fn truncate_output(output: String) -> String {
    if output.len() <= MAX_TOOL_OUTPUT_CHARS {
        return output;
    }
    let mut cut = MAX_TOOL_OUTPUT_CHARS;
    while !output.is_char_boundary(cut) {
        cut -= 1;
    }
    // End on a whole line so a cut never splits a diff row.
    let cut = output[..cut].rfind('\n').map(|i| i + 1).unwrap_or(cut);
    format!(
        "{}\n[output cut at {MAX_TOOL_OUTPUT_CHARS} characters; ask for less: a single hunk \
         with get_hunk, a narrower line range, or one file]\n",
        &output[..cut]
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn fixture() -> (tempfile::TempDir, ReviewWorkspace) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-b", "main"]);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/lib.rs"),
            "pub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    2\n}\n",
        )
        .unwrap();
        std::fs::write(root.join("src/util.rs"), "pub fn helper() {}\n").unwrap();
        std::fs::write(root.join(".gitignore"), ".env\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "init"]);
        git(root, &["checkout", "-b", "feat/tools"]);
        std::fs::write(
            root.join("src/lib.rs"),
            "pub fn alpha() -> i32 {\n    1\n}\n\npub fn beta() -> i32 {\n    3\n}\n\npub fn gamma() {}\n",
        )
        .unwrap();
        std::fs::write(root.join(".env"), "API_KEY=super-secret\n").unwrap();
        let ws = ReviewWorkspace::open(root, None, DiffTarget::BranchAndWorkingTree).unwrap();
        (dir, ws)
    }

    #[test]
    fn specs_cover_the_review_surface_without_resolve_or_publish() {
        let specs = review_tool_specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            vec![
                "get_review_summary",
                "get_file_diff",
                "get_hunk",
                "read_repo_file",
                "get_ast_symbols",
                "list_open_comments",
                "propose_review_comment",
                "reply_to_comment",
                "mark_comment_addressed",
                "get_pr_and_issue_context",
            ]
        );
        for spec in &specs {
            assert_eq!(spec.input_schema["type"], "object", "{}", spec.name);
            assert!(!spec.name.contains("resolve") && !spec.name.contains("publish"));
        }
        assert_eq!(
            describe_tool_call("get_hunk", &json!({"path": "a.rs", "hunk_index": 2})),
            "get_hunk a.rs hunk 2"
        );
        assert_eq!(
            describe_tool_call("reply_to_comment", &json!({"comment_id": 7})),
            "reply_to_comment #7"
        );
    }

    #[test]
    fn summary_diff_and_hunk_tools_render_bounded_review_data() {
        let (_dir, ws) = fixture();
        let tools = ReviewTools::new(&ws, "assistant");

        let summary: Value =
            serde_json::from_str(&tools.call("get_review_summary", &json!({})).unwrap()).unwrap();
        assert_eq!(summary["branch"], "feat/tools");
        assert_eq!(summary["total_files"], 1);
        assert_eq!(summary["files"][0]["path"], "src/lib.rs");
        assert_eq!(summary["pending_comment_proposals"], 0);

        let diff = tools
            .call("get_file_diff", &json!({"path": "./src/lib.rs"}))
            .unwrap();
        assert!(diff.starts_with("src/lib.rs [M]"), "{diff}");
        assert!(diff.contains("hunk 0 · hash "));
        assert!(diff.contains("     6        -     2"), "{diff}");
        assert!(diff.contains("            6 +     3"), "{diff}");
        assert!(diff.contains("+ pub fn gamma() {}"));

        let hunk = tools
            .call(
                "get_hunk",
                &json!({"path": "src/lib.rs", "hunk_index": 0, "context_lines": 0}),
            )
            .unwrap();
        assert!(hunk.contains("hunk 0"));
        assert!(!hunk.contains("pub fn alpha"));

        assert!(
            tools
                .call("get_hunk", &json!({"path": "src/lib.rs", "hunk_index": 9}))
                .unwrap_err()
                .contains("out of range")
        );
        assert!(
            tools
                .call("get_hunk", &json!({"path": "src/lib.rs"}))
                .unwrap_err()
                .contains("hunk_index")
        );
        assert!(
            tools
                .call("get_file_diff", &json!({"path": "src/util.rs"}))
                .unwrap_err()
                .contains("not a changed file")
        );
        assert!(
            tools
                .call("no_such_tool", &json!({}))
                .unwrap_err()
                .contains("Unknown tool")
        );
    }

    #[test]
    fn a_proposal_on_a_file_the_review_does_not_change_is_refused() {
        let (_dir, ws) = fixture();
        let tools = ReviewTools::new(&ws, "assistant");
        // `src/util.rs` is in the repository but not among the changes.
        let err = tools
            .call(
                "propose_review_comment",
                &json!({"path": "src/util.rs", "line": 1, "body": "Rename this."}),
            )
            .unwrap_err();
        assert!(err.contains("not a changed file"), "{err}");
        // A draft on the file as a whole, which needs no diff, is refused the same way.
        let err = tools
            .call(
                "propose_review_comment",
                &json!({"path": "src/util.rs", "body": "Split this file."}),
            )
            .unwrap_err();
        assert!(err.contains("not a changed file"), "{err}");
        assert!(
            ws.store
                .list_comment_proposals(ws.session.id, false)
                .unwrap()
                .is_empty()
        );
        tools
            .call(
                "propose_review_comment",
                &json!({"path": "src/lib.rs", "line": 6, "body": "Why 3?"}),
            )
            .unwrap();
    }

    /// A branch that bumps one submodule pointer and replaces a file by another. Pointers
    /// are index entries of mode 160000; no submodule is cloned and the ids exist nowhere.
    fn submodule_fixture() -> (tempfile::TempDir, ReviewWorkspace) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let gitlink = |path: &str, id: &str| {
            let info = format!("160000,{id},{path}");
            git(root, &["update-index", "--add", "--cacheinfo", &info]);
        };
        git(root, &["init", "-b", "main"]);
        std::fs::write(root.join("lib.rs"), "pub fn one() {}\n").unwrap();
        std::fs::write(root.join("tool"), "#!/bin/sh\n").unwrap();
        git(root, &["add", "."]);
        gitlink("vendor/dep", &"1".repeat(40));
        git(root, &["commit", "-m", "init"]);
        git(root, &["checkout", "-b", "feat/deps"]);
        std::fs::write(root.join("lib.rs"), "pub fn two() {}\n").unwrap();
        git(root, &["add", "lib.rs"]);
        gitlink("vendor/dep", &"2".repeat(40));
        std::fs::remove_file(root.join("tool")).unwrap();
        git(root, &["update-index", "--force-remove", "tool"]);
        gitlink("tool", &"3".repeat(40));
        git(root, &["commit", "-m", "deps"]);
        let ws = ReviewWorkspace::open(root, None, DiffTarget::BranchAndWorkingTree).unwrap();
        (dir, ws)
    }

    #[test]
    fn submodule_pointers_reach_every_tool_with_their_commit_ids() {
        let (_dir, ws) = submodule_fixture();
        let tools = ReviewTools::new(&ws, "assistant");
        let (old, new) = ("1".repeat(40), "2".repeat(40));

        let summary: Value =
            serde_json::from_str(&tools.call("get_review_summary", &json!({})).unwrap()).unwrap();
        let files = summary["files"].as_array().unwrap();
        let paths: Vec<&str> = files.iter().map(|f| f["path"].as_str().unwrap()).collect();
        assert_eq!(paths, ["lib.rs", "tool", "vendor/dep"]);
        // A file row says nothing about submodules.
        assert!(files[0].get("submodule").is_none(), "{}", files[0]);
        // A file replaced by a submodule is the file's row, and names the pointer too.
        assert_eq!(files[1]["kind"], "D");
        assert_eq!(files[1]["deletions"], 1);
        assert_eq!(
            files[1]["submodule"]["summary"],
            "file deleted, submodule added at 3333333"
        );
        assert_eq!(files[1]["submodule"]["new_commit"], "3".repeat(40));
        // A pointer that moved is a row of its own, with both ids in full.
        assert_eq!(files[2]["kind"], "S");
        assert_eq!(files[2]["bucket"], "Config & Build");
        assert_eq!(
            files[2]["submodule"],
            json!({
                "old_commit": old,
                "new_commit": new,
                "summary": "submodule bumped 1111111..2222222",
            })
        );

        // Its "diff" is the two ids; nothing is read and there are no hunks to list.
        let diff = tools
            .call("get_file_diff", &json!({"path": "vendor/dep"}))
            .unwrap();
        assert_eq!(
            diff,
            format!(
                "vendor/dep [S] +0 -0 · file status: unreviewed · 0 hunk(s)\n\
                 submodule bumped 1111111..2222222\n\
                 \x20 Submodule: vendor/dep\n\
                 \x20 Was: {old}\n\
                 \x20 Now: {new}\n\
                 (submodule pointer; no file and no textual diff. Only the pointer is shown. \
                 The submodule's commits are in its own repository, which is not read.)\n"
            )
        );
        let hunk = tools
            .call("get_hunk", &json!({"path": "vendor/dep", "hunk_index": 0}))
            .unwrap();
        assert_eq!(hunk, diff);

        // The file half of the replaced path keeps its lines, under the pointer sentence.
        let diff = tools
            .call("get_file_diff", &json!({"path": "tool"}))
            .unwrap();
        assert!(diff.starts_with("tool [D] +0 -1"), "{diff}");
        assert!(
            diff.contains("\nfile deleted, submodule added at 3333333\n"),
            "{diff}"
        );
        assert!(
            diff.contains(&format!("  Now: {}\n", "3".repeat(40))),
            "{diff}"
        );
        assert!(diff.contains("- #!/bin/sh"), "{diff}");
        assert!(!diff.contains("no textual diff"), "{diff}");

        // Asking for the pointer as a file answers with what it is, for every version.
        for source in ["working_tree", "head", "base"] {
            let read = tools
                .call(
                    "read_repo_file",
                    &json!({"path": "vendor/dep", "source": source}),
                )
                .unwrap();
            assert!(
                read.starts_with(
                    "vendor/dep is a submodule, not a file: submodule bumped 1111111..2222222\n"
                ),
                "{read}"
            );
        }
        let symbols = tools
            .call("get_ast_symbols", &json!({"path": "vendor/dep"}))
            .unwrap();
        assert!(symbols.starts_with("vendor/dep is a submodule, not a file"));

        // A comment on a pointer is about the row: a line number has nothing to point at.
        let proposed: Value = serde_json::from_str(
            &tools
                .call(
                    "propose_review_comment",
                    &json!({"path": "vendor/dep", "line": 4, "body": "Pin a release tag?"}),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(proposed["location"], "vendor/dep");
        let proposals = ws
            .store
            .list_comment_proposals(ws.session.id, true)
            .unwrap();
        assert_eq!(proposals[0].anchor_kind, AnchorKind::File);
        assert_eq!(proposals[0].start_line, None);
    }

    #[test]
    fn the_symbols_of_a_file_over_the_load_limit_are_none_rather_than_missing() {
        let (dir, ws) = fixture();
        let big = "// filler line\n".repeat(crate::MAX_FILE_BYTES / 10);
        assert!(big.len() > crate::MAX_FILE_BYTES);
        std::fs::write(dir.path().join("src/big.rs"), big).unwrap();
        let tools = ReviewTools::new(&ws, "assistant");
        let answer = tools
            .call("get_ast_symbols", &json!({"path": "src/big.rs"}))
            .unwrap();
        assert!(!answer.contains("does not exist"), "{answer}");
    }

    #[test]
    fn read_repo_file_is_bounded_and_refuses_ignored_or_outside_paths() {
        let (_dir, ws) = fixture();
        let tools = ReviewTools::new(&ws, "assistant");

        let head = tools
            .call(
                "read_repo_file",
                &json!({"path": "src/lib.rs", "start_line": 5, "end_line": 6}),
            )
            .unwrap();
        assert!(head.starts_with("src/lib.rs (working_tree) lines 5-6 of 9"));
        assert!(head.contains("     6      3"));
        assert!(head.contains("3 more line(s); continue from start_line 7"));

        let base = tools
            .call(
                "read_repo_file",
                &json!({"path": "src/lib.rs", "source": "base", "start_line": 6, "end_line": 6}),
            )
            .unwrap();
        assert!(base.contains("     6      2"), "{base}");

        let unchanged = tools
            .call("read_repo_file", &json!({"path": "src/util.rs"}))
            .unwrap();
        assert!(unchanged.contains("pub fn helper() {}"));

        // Ignored files (local secrets) and paths outside the repository are never readable.
        let ignored = tools
            .call("read_repo_file", &json!({"path": ".env"}))
            .unwrap_err();
        assert!(ignored.contains("not a tracked or non-ignored file"));
        let ignored_symbols = tools
            .call("get_ast_symbols", &json!({"path": ".env"}))
            .unwrap_err();
        assert!(ignored_symbols.contains("not a tracked or non-ignored file"));
        for bad in [
            "../outside.txt",
            "/etc/passwd",
            "src/../../x",
            "C:\\secrets",
        ] {
            let err = tools
                .call("read_repo_file", &json!({"path": bad}))
                .unwrap_err();
            assert!(err.contains("not a repo-relative path"), "{bad}: {err}");
        }
        assert!(
            tools
                .call(
                    "read_repo_file",
                    &json!({"path": "src/lib.rs", "source": "stash"})
                )
                .unwrap_err()
                .contains("Unknown source")
        );
    }

    #[test]
    fn a_proposal_takes_a_label_the_older_tag_or_a_prefix_of_its_body() {
        use crate::comment_labels::{CustomLabel, LabelIcon};

        let (_dir, ws) = fixture();
        let labels = LabelSet::with_custom([CustomLabel {
            name: "security".into(),
            icon: LabelIcon::Flag,
            blocking: true,
        }]);
        let tools = ReviewTools::new(&ws, "assistant").with_settings(ToolSettings {
            labels,
            ..ToolSettings::default()
        });
        let propose = |args: Value| tools.call("propose_review_comment", &args);
        let path = "src/lib.rs";

        propose(json!({"path": path, "label": "security", "body": "Escape this."})).unwrap();
        propose(json!({"path": path, "label": "praise", "body": "Neat."})).unwrap();
        propose(json!({"path": path, "tag": "nit", "body": "Spacing."})).unwrap();
        propose(json!({"path": path, "tag": "nit", "label": "question", "body": "Why?"})).unwrap();
        propose(json!({"path": path, "body": "change (blocking): Fix the bound."})).unwrap();
        propose(json!({"path": path, "body": "Note: just text."})).unwrap();
        propose(json!({"path": path, "label": "blocker", "blocking": false, "body": "Later."}))
            .unwrap();
        propose(json!({"path": path, "label": "nit", "body": "nit: Twice."})).unwrap();
        propose(json!({"path": path, "label": "nit", "body": "question: Kept."})).unwrap();
        let read: Vec<_> = ws
            .store
            .list_comment_proposals(ws.session.id, true)
            .unwrap()
            .into_iter()
            .map(|p| (p.label, p.blocking, p.body))
            .collect();
        let expected = [
            ("security", true, "Escape this."),
            ("praise", false, "Neat."),
            ("nit", false, "Spacing."),
            ("question", false, "Why?"),
            ("change", true, "Fix the bound."),
            ("comment", false, "Note: just text."),
            ("blocker", false, "Later."),
            ("nit", false, "Twice."),
            ("nit", false, "question: Kept."),
        ];
        assert_eq!(read.len(), expected.len());
        for (got, want) in read.iter().zip(expected) {
            assert_eq!((got.0.as_str(), got.1, got.2.as_str()), want);
        }

        let err = propose(json!({"path": path, "label": "Not Valid", "body": "x"})).unwrap_err();
        assert!(err.contains("lowercase word"), "{err}");
        let err = propose(json!({"path": path, "label": "x", "blocking": "yes", "body": "x"}))
            .unwrap_err();
        assert!(err.contains("blocking must be true or false"), "{err}");

        let specs = tools.specs();
        let schema = &specs
            .iter()
            .find(|s| s.name == "propose_review_comment")
            .unwrap()
            .input_schema;
        let described = schema["properties"]["label"]["description"]
            .as_str()
            .unwrap();
        assert!(
            described.contains(
                "blocker (blocking), change, question, nit, comment, security (blocking)"
            ),
            "{described}"
        );
        let names: Vec<_> = specs.iter().map(|s| s.name).collect();
        let system: Vec<_> = review_tool_specs().iter().map(|s| s.name).collect();
        assert_eq!(names, system);
    }

    #[test]
    fn symbols_comments_and_proposals_respect_the_human_owned_lifecycle() {
        let (_dir, ws) = fixture();
        let tools = ReviewTools::new(&ws, "assistant");

        let symbols: Value = serde_json::from_str(
            &tools
                .call("get_ast_symbols", &json!({"path": "src/lib.rs"}))
                .unwrap(),
        )
        .unwrap();
        let changed: Vec<&str> = symbols["changed_symbols"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        assert!(changed.contains(&"gamma"), "{changed:?}");
        assert!(symbols["symbols"].as_array().unwrap().len() >= 3);

        // Proposing a comment records a draft only; no review comment exists yet.
        let proposed: Value = serde_json::from_str(
            &tools
                .call(
                    "propose_review_comment",
                    &json!({"path": "src/lib.rs", "line": 6, "tag": "blocker", "body": "Why 3?"}),
                )
                .unwrap(),
        )
        .unwrap();
        assert_eq!(proposed["location"], "src/lib.rs:6");
        assert_eq!(proposed["state"], "pending");
        assert!(
            ws.store
                .list_comments(ws.session.id, None)
                .unwrap()
                .is_empty()
        );
        let proposals = ws
            .store
            .list_comment_proposals(ws.session.id, true)
            .unwrap();
        assert_eq!(proposals.len(), 1);
        assert_eq!(proposals[0].label, "blocker");
        assert_eq!(proposals[0].author_name, "assistant");
        assert_eq!(proposals[0].snippet.as_deref(), Some("+    3"));
        assert!(proposals[0].hunk_hash.is_some());

        assert!(
            tools
                .call(
                    "propose_review_comment",
                    &json!({"path": "src/lib.rs", "body": " "})
                )
                .unwrap_err()
                .contains("missing string 'body'")
        );
        assert!(
            tools
                .call(
                    "propose_review_comment",
                    &json!({"path": "src/lib.rs", "body": "x", "tag": "resolved"})
                )
                .unwrap_err()
                .contains("Unknown tag")
        );

        // Once the reviewer accepts it, agents may reply and mark it addressed, never resolve.
        let comment = ws.store.accept_comment_proposal(proposals[0].id).unwrap();
        tools
            .call(
                "mark_comment_addressed",
                &json!({"comment_id": comment.id, "reply": "Fixed."}),
            )
            .unwrap();
        tools
            .call(
                "reply_to_comment",
                &json!({"comment_id": comment.id, "body": "See also beta.", "author_name": "codex"}),
            )
            .unwrap();
        let listed: Value = serde_json::from_str(
            &tools
                .call("list_open_comments", &json!({"path": "src/lib.rs"}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(listed["comments"][0]["state"], "addressed");
        assert_eq!(
            listed["comments"][0]["replies"][0]["author_name"],
            "assistant"
        );
        assert_eq!(listed["comments"][0]["replies"][1]["author_name"], "codex");
        let none: Value = serde_json::from_str(
            &tools
                .call("list_open_comments", &json!({"include_addressed": false}))
                .unwrap(),
        )
        .unwrap();
        assert!(none["comments"].as_array().unwrap().is_empty());

        let context: Value =
            serde_json::from_str(&tools.call("get_pr_and_issue_context", &json!({})).unwrap())
                .unwrap();
        assert!(context["pull_request"].is_null());
        assert!(
            context["note"]
                .as_str()
                .unwrap()
                .contains("Nothing is cached")
        );
    }

    #[test]
    fn threads_nobody_said_are_resolved_or_not_are_not_called_unresolved() {
        let mut pr = crate::providers::sample_discussion_context()
            .pull_request
            .unwrap();
        assert!(compact_pull_request(&pr)["unresolved_threads"].is_u64());
        pr.discussion.resolved_unknown = true;
        let compact = compact_pull_request(&pr);
        assert!(compact["unresolved_threads"].is_null());
        assert!(compact["discussion_note"].is_string());
    }

    #[test]
    fn the_context_tool_carries_the_discussion_and_says_what_was_cut() {
        let (_dir, ws) = fixture();
        let mut pr = crate::providers::sample_discussion_context()
            .pull_request
            .unwrap();
        pr.discussion.cut.conversation = true;
        ws.store.upsert_pr_cache(ws.session.id, &pr).unwrap();
        let tools = ReviewTools::new(&ws, "assistant");
        let out: Value =
            serde_json::from_str(&tools.call("get_pr_and_issue_context", &json!({})).unwrap())
                .unwrap();
        let pr_out = &out["pull_request"];
        assert_eq!(pr_out["discussion"][0]["what"], "requested changes");
        assert_eq!(pr_out["discussion"][1]["author"], "author");
        let outdated = pr_out["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["is_outdated"] == true)
            .unwrap();
        assert_eq!(outdated["original_line"], 17);
        assert!(outdated["line"].is_null());
        assert!(outdated.get("diff_hunk").is_none());
        assert!(pr_out["omitted"].is_null());
        assert!(
            out["discussion_note"]
                .as_str()
                .unwrap()
                .contains("conversation comments")
        );

        let summary: Value =
            serde_json::from_str(&tools.call("get_review_summary", &json!({})).unwrap()).unwrap();
        assert_eq!(summary["pull_request"]["review_threads"], 3);
        assert_eq!(summary["pull_request"]["outdated_threads"], 1);
        assert!(summary["pull_request"].get("threads").is_none());
    }

    #[test]
    fn a_long_discussion_never_pushes_the_issues_out_of_the_context_tool() {
        let (dir, _) = fixture();
        git(dir.path(), &["checkout", "-b", "fix/proj-12-tools"]);
        let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
        let mut pr = crate::providers::sample_discussion_context()
            .pull_request
            .unwrap();
        let long = "A remark that goes on for a while about the code under it. ".repeat(40);
        let template = pr.threads[0].clone();
        pr.threads = (0..300)
            .map(|i| {
                let mut t = template.clone();
                t.id = format!("t{i}");
                t.diff_hunk = Some("@@ -1 +1 @@\n+let x = 1;\n".repeat(50));
                t.comments[0].body = long.clone();
                t
            })
            .collect();
        ws.store.upsert_pr_cache(ws.session.id, &pr).unwrap();
        ws.store
            .upsert_issue_cache(&crate::providers::IssueInfo {
                acceptance_criteria_md: Some("- Every tool answers in bounded output".into()),
                ..crate::providers::IssueInfo::new(
                    crate::issues::IssueId::jira("jira.example.com", "PROJ-12"),
                    "PROJ-12",
                    "jira",
                    "https://jira.example.com/browse/PROJ-12",
                    "Tools",
                    crate::issues::state::jira_state(Some("new"), "Open", None),
                )
            })
            .unwrap();
        ws.store
            .upsert_autolink(&crate::autolinks::Autolink {
                key_prefix: "PROJ-".into(),
                url_template: "https://jira.example.com/browse/PROJ-<num>".into(),
                is_alphanumeric: false,
            })
            .unwrap();
        let tools = ReviewTools::new(&ws, "assistant");
        let text = tools.call("get_pr_and_issue_context", &json!({})).unwrap();
        assert!(text.len() <= MAX_TOOL_OUTPUT_CHARS, "{}", text.len());
        let out: Value = serde_json::from_str(&text).expect("the answer is whole JSON");
        assert_eq!(
            out["issues"][0]["acceptance_criteria_md"],
            "- Every tool answers in bounded output"
        );
        let shown = out["pull_request"]["threads"].as_array().unwrap().len();
        assert!(shown > 0 && shown < 300, "{shown}");
        assert!(
            out["pull_request"]["omitted"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{} more review threads", 300 - shown))
        );
        let summary = tools.call("get_review_summary", &json!({})).unwrap();
        assert!(summary.len() < 10_000, "{}", summary.len());
    }

    #[test]
    fn many_short_comments_and_a_long_description_still_answer_whole_json() {
        let (dir, _) = fixture();
        let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
        let mut pr = crate::providers::sample_discussion_context()
            .pull_request
            .unwrap();
        pr.body = "A description that says a lot. ".repeat(200);
        let template = pr.threads[0].clone();
        // Short comments are where pretty-printing adds the most to what compact JSON counts.
        pr.threads = (0..2_000)
            .map(|i| {
                let mut t = template.clone();
                t.id = format!("t{i}");
                t.comments.truncate(1);
                t.comments[0].body = "ok".into();
                t
            })
            .collect();
        ws.store.upsert_pr_cache(ws.session.id, &pr).unwrap();
        let tools = ReviewTools::new(&ws, "assistant");
        let text = tools.call("get_pr_and_issue_context", &json!({})).unwrap();
        assert!(text.len() <= MAX_TOOL_OUTPUT_CHARS, "{}", text.len());
        let out: Value = serde_json::from_str(&text).expect("the answer is whole JSON");
        assert!(
            out["pull_request"]["body"]
                .as_str()
                .unwrap()
                .starts_with("A description")
        );
        let shown = out["pull_request"]["threads"].as_array().unwrap().len();
        assert!(shown > 0 && shown < 2_000, "{shown}");
        assert!(
            out["pull_request"]["omitted"]
                .as_str()
                .unwrap()
                .starts_with(&format!("{} more review threads", 2_000 - shown))
        );
    }

    #[test]
    fn the_context_tools_name_the_primary_issue_its_source_and_link() {
        let (dir, _) = fixture();
        git(dir.path(), &["checkout", "-b", "fix/proj-12-tools"]);
        git(dir.path(), &["add", "src"]);
        git(dir.path(), &["commit", "-m", "Tidy", "-m", "Refs: PROJ-40"]);
        let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
        ws.store
            .upsert_autolink(&crate::autolinks::Autolink {
                key_prefix: "PROJ-".into(),
                url_template: "https://jira.example.com/browse/PROJ-<num>".into(),
                is_alphanumeric: false,
            })
            .unwrap();
        let tools = ReviewTools::new(&ws, "assistant");

        for tool in ["get_pr_and_issue_context", "get_review_summary"] {
            let out: Value = serde_json::from_str(&tools.call(tool, &json!({})).unwrap()).unwrap();
            assert_eq!(out["primary_issue"]["key"], "PROJ-12", "{tool}");
            assert_eq!(
                out["primary_issue"]["url"],
                "https://jira.example.com/browse/PROJ-12"
            );
            assert_eq!(out["primary_issue"]["sources"], json!(["branch"]));
            assert_eq!(out["primary_issue"]["pinned"], false);
            assert_eq!(out["references"][1]["key"], "PROJ-40");
            assert_eq!(out["references"][1]["sources"], json!(["commit_body"]));
            assert_eq!(
                out["references"][1]["url"],
                "https://jira.example.com/browse/PROJ-40"
            );
        }
    }

    #[test]
    fn oversized_output_is_cut_on_a_line_boundary_with_a_notice() {
        let long: String = (0..5_000).map(|i| format!("line {i}\n")).collect();
        let cut = truncate_output(long.clone());
        assert!(cut.len() < long.len());
        assert!(cut.contains("[output cut at 30000 characters"));
        let body = cut.split("\n[output cut").next().unwrap();
        assert!(body.ends_with('\n') || body.ends_with(char::is_numeric));
        assert_eq!(truncate_output("short".to_string()), "short");

        let wide = "x".repeat(MAX_LINE_CHARS + 50);
        assert!(clip_line(&wide).ends_with("…[line cut]"));
    }
}
