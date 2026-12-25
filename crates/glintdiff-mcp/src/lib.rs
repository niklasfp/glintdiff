//! Stdio MCP server for coding-agent review handoff (`glintdiff mcp`).
//!
//! Serves the review-scoped tool registry from `glintdiff_core::assistant::tools`, the same
//! tools the in-app assistant uses. Enforces `AGENTS.md` Core Invariant #6: agents may read
//! review data, propose draft comments, post replies, and mark comments `Addressed` — NEVER
//! `Resolved` (comment resolution is strictly human-owned).
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::io::{self, BufRead, Write};
use std::path::Path;

use serde_json::{Value, json};

use glintdiff_core::ReviewWorkspace;
use glintdiff_core::assistant::{ReviewTools, ToolSettings};
use glintdiff_core::config_paths::ConfigPaths;
use glintdiff_core::git::DiffTarget;

/// Author recorded on replies and proposals when a tool call does not name one.
const DEFAULT_AGENT_NAME: &str = "coding-agent";

/// The settings file, read again for each request. What there is to say about it goes to
/// stderr, once and not for every request.
pub struct SavedSettings {
    paths: ConfigPaths,
    last: RefCell<LastRead>,
}

#[derive(Default)]
struct LastRead {
    /// The settings read last; `None` until a read went well.
    settings: Option<ToolSettings>,
    /// What was said on stderr about the last read.
    said: Vec<String>,
}

impl SavedSettings {
    pub fn new(paths: ConfigPaths) -> Self {
        Self {
            paths,
            last: RefCell::default(),
        }
    }

    /// The settings as the file has them now. While it cannot be read they stay as they were,
    /// or are the defaults when it never could.
    pub fn read(&self) -> ToolSettings {
        let mut last = self.last.borrow_mut();
        let (config, problem) = self.paths.load_or_defaults();
        let (labels, mut notes) = config.comments.label_set();
        let mut settings = ToolSettings {
            labels,
            links: config.issue_links,
        };
        match problem {
            None => last.settings = Some(settings.clone()),
            Some(problem) => {
                let used = match &last.settings {
                    Some(before) => {
                        settings = before.clone();
                        "the ones read before stay in use"
                    }
                    None => "the defaults are used",
                };
                notes = vec![format!(
                    "the settings could not be read, so {used}: {problem}"
                )];
            }
        }
        for note in notes.iter().filter(|note| !last.said.contains(note)) {
            eprintln!("warning: {note}");
        }
        last.said = notes;
        settings
    }
}

/// Runs a synchronous newline-delimited JSON-RPC 2.0 MCP server over `reader` / `writer`,
/// serving the review tool registry shared with the in-app assistant for `target`.
/// `settings` gives the reviewer's comment labels, which the comment tools list and default to,
/// and issue links. It is asked for each request, because a server runs as long as its agent
/// does and the reviewer can change them meanwhile ([`SavedSettings`]).
pub fn run_stdio_server<R: BufRead, W: Write>(
    repo_path: &Path,
    cli_base: Option<&str>,
    target: &DiffTarget,
    settings: &dyn Fn() -> ToolSettings,
    reader: R,
    mut writer: W,
) -> io::Result<()> {
    for line_res in reader.lines() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                writeln!(writer, "{err_resp}")?;
                writer.flush()?;
                continue;
            }
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(Value::Null);

        // Notifications (no `id`) receive no response.
        let Some(req_id) = id else {
            continue;
        };

        let response = handle_request(
            repo_path,
            cli_base,
            target,
            &settings(),
            req_id,
            method,
            &params,
        );
        writeln!(writer, "{response}")?;
        writer.flush()?;
    }
    Ok(())
}

fn handle_request(
    repo_path: &Path,
    cli_base: Option<&str>,
    target: &DiffTarget,
    settings: &ToolSettings,
    id: Value,
    method: &str,
    params: &Value,
) -> Value {
    match method {
        "initialize" => {
            let negotiated_version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .filter(|v| matches!(*v, "2024-11-05" | "2025-03-26"))
                .unwrap_or("2025-03-26");
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": negotiated_version,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "glintdiff-mcp",
                        "version": glintdiff_core::APP_VERSION
                    }
                }
            })
        }
        "ping" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        }),
        "tools/list" => {
            let tools: Vec<Value> =
                glintdiff_core::assistant::review_tool_specs_for(&settings.labels)
                    .into_iter()
                    .map(|tool| {
                        json!({
                            "name": tool.name,
                            "description": tool.description,
                            "inputSchema": tool.input_schema
                        })
                    })
                    .collect();
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tools }
            })
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match dispatch_tool(repo_path, cli_base, target, settings, name, &args) {
                Ok(text) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": text }]
                    }
                }),
                Err(msg) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": msg }]
                    }
                }),
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        }),
    }
}

fn dispatch_tool(
    repo_path: &Path,
    cli_base: Option<&str>,
    target: &DiffTarget,
    settings: &ToolSettings,
    name: &str,
    args: &Value,
) -> std::result::Result<String, String> {
    let ws =
        ReviewWorkspace::open(repo_path, cli_base, target.clone()).map_err(|e| e.to_string())?;
    ReviewTools::new(&ws, DEFAULT_AGENT_NAME)
        .with_settings(settings.clone())
        .call(name, args)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::process::Command;

    use glintdiff_core::comment_labels::LabelSet;
    use glintdiff_core::store::{AnchorKind, CommentState, DiffSide, NewComment};

    use super::*;

    #[test]
    fn mcp_lists_comments_and_marks_addressed_never_resolved() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .env("GIT_AUTHOR_NAME", "T")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "T")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .output()
                .unwrap();
            assert!(out.status.success());
        };
        git(&["init", "-b", "main"]);
        std::fs::write(dir.path().join("a.rs"), "fn a() {}\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "init"]);
        std::fs::write(dir.path().join("a.rs"), "fn a() { let _ = 1; }\n").unwrap();

        let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
        let c = ws
            .store
            .add_comment(&NewComment {
                session_id: ws.session.id,
                path: Some("a.rs".into()),
                anchor_kind: AnchorKind::Line,
                side: DiffSide::New,
                start_line: Some(1),
                end_line: Some(1),
                hunk_hash: Some("hh".into()),
                label: "change".into(),
                blocking: false,
                body: "Rename variable".into(),
                snippet: None,
            })
            .unwrap();

        let input = format!(
            "{}\n{}\n{}\n{}\n",
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            json!({
                "jsonrpc":"2.0",
                "id":3,
                "method":"tools/call",
                "params":{"name":"get_file_diff","arguments":{"path":"a.rs"}}
            }),
            json!({
                "jsonrpc":"2.0",
                "id":4,
                "method":"tools/call",
                "params":{
                    "name":"propose_review_comment",
                    "arguments":{"path":"a.rs","line":1,"body":"Unused binding?"}
                }
            }),
            json!({
                "jsonrpc":"2.0",
                "id":2,
                "method":"tools/call",
                "params":{
                    "name":"mark_comment_addressed",
                    "arguments":{"comment_id": c.id, "reply":"Renamed variable."}
                }
            })
        );

        let mut out = Vec::new();
        run_stdio_server(
            dir.path(),
            None,
            &DiffTarget::BranchAndWorkingTree,
            &|| ToolSettings {
                labels: LabelSet::with_custom([glintdiff_core::comment_labels::CustomLabel {
                    name: "praise".into(),
                    icon: glintdiff_core::comment_labels::LabelIcon::Star,
                    blocking: false,
                }]),
                ..ToolSettings::default()
            },
            Cursor::new(input.as_bytes()),
            &mut out,
        )
        .unwrap();
        let output = String::from_utf8(out).unwrap();
        assert!(output.contains("mark_comment_addressed"));
        assert!(!output.contains("resolve_comment"));
        // The comment tools list the reviewer's labels.
        assert!(
            output.contains("nit, comment, praise. Another lowercase word"),
            "{output}"
        );

        // The server exposes the shared review tool registry, including diff access and
        // draft proposals, which stay drafts until the reviewer accepts them.
        let responses: Vec<Value> = output
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let listed: Vec<&str> = responses[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        for expected in [
            "get_review_summary",
            "get_file_diff",
            "get_hunk",
            "read_repo_file",
            "get_ast_symbols",
            "propose_review_comment",
            "get_pr_and_issue_context",
        ] {
            assert!(listed.contains(&expected), "missing tool {expected}");
        }
        let diff_text = responses[1]["result"]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert!(diff_text.starts_with("a.rs [M]"), "{diff_text}");
        assert!(responses[2]["result"].get("isError").is_none());
        let proposals = ws
            .store
            .list_comment_proposals(ws.session.id, true)
            .unwrap();
        assert_eq!(proposals.len(), 1);
        assert_eq!(proposals[0].author_name, "coding-agent");

        let comments = ws.store.list_comments(ws.session.id, None).unwrap();
        assert_eq!(comments[0].state, CommentState::Addressed);
        assert_eq!(comments[0].replies.len(), 1);
    }
}
