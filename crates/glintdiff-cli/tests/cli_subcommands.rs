//! CLI smoke tests for `glintdiff summary`, `glintdiff export`, and `glintdiff mcp`.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

use chrono::Utc;
use glintdiff_core::ReviewWorkspace;
use glintdiff_core::config::McpServerConfig;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::mcp_client::McpClient;
use glintdiff_core::providers::{CiCheck, IssueInfo, LinkedDocument, PullRequestInfo};
use glintdiff_core::store::{AnchorKind, CommentState, DiffSide, NewComment};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .output()
        .expect("git");
    assert!(out.status.success());
}

#[test]
fn cli_summary_export_and_mcp_subcommands_work() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-b", "main"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "init"]);
    git(dir.path(), &["checkout", "-b", "feat/cli"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 2 }\n").unwrap();

    let bin = env!("CARGO_BIN_EXE_glintdiff");

    // 1. `glintdiff summary --json`
    let sum = Command::new(bin)
        .args(["--repo", dir.path().to_str().unwrap(), "summary", "--json"])
        .output()
        .unwrap();
    assert!(
        sum.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&sum.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&sum.stdout).unwrap();
    assert_eq!(parsed["branch"], "feat/cli");
    assert_eq!(parsed["total_files"], 1);

    // 2. `glintdiff export --format ai-prompt`
    let exp = Command::new(bin)
        .args([
            "--repo",
            dir.path().to_str().unwrap(),
            "export",
            "--format",
            "ai-prompt",
        ])
        .output()
        .unwrap();
    assert!(exp.status.success());
    let exp_txt = String::from_utf8(exp.stdout).unwrap();
    assert!(exp_txt.contains("Code Review Feedback to Address"));

    // 3. `glintdiff mcp` handles initialize over stdio
    let mut child = Command::new(bin)
        .args(["--repo", dir.path().to_str().unwrap(), "mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{}}}}"#
        )
        .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let mcp_out = String::from_utf8(out.stdout).unwrap();
    assert!(mcp_out.contains("glintdiff-mcp"));
}

#[test]
fn stdio_mcp_client_drives_glintdiff_mcp_server_and_summary_surfaces_cached_pr_and_jira() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-b", "main"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "init"]);
    git(dir.path(), &["checkout", "-b", "feat/PROJ-77-mcp-handoff"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 42 }\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "PROJ-77: return 42"]);

    // Seed SQLite cache with a comment, PR metadata, and a Jira issue.
    let ws = ReviewWorkspace::open(dir.path(), None, DiffTarget::BranchAndWorkingTree).unwrap();
    let comment = ws
        .store
        .add_comment(&NewComment {
            session_id: ws.session.id,
            path: Some("lib.rs".into()),
            anchor_kind: AnchorKind::Line,
            side: DiffSide::New,
            start_line: Some(1),
            end_line: Some(1),
            hunk_hash: Some("hash-1".into()),
            label: "change".into(),
            blocking: false,
            body: "Document why 42 is returned".into(),
            snippet: Some("+pub fn v() -> i32 { 42 }".into()),
        })
        .unwrap();
    ws.store
        .upsert_pr_cache(
            ws.session.id,
            &PullRequestInfo {
                provider: "github".into(),
                number: 19,
                url: "https://github.com/acme/repo/pull/19".into(),
                title: "PROJ-77: Return 42".into(),
                body: String::new(),
                base_ref: "main".into(),
                head_ref: "feat/PROJ-77-mcp-handoff".into(),
                state: "open".into(),
                checks: vec![CiCheck {
                    name: "CI".into(),
                    status: "completed".into(),
                    conclusion: Some("success".into()),
                    details_url: None,
                    ..Default::default()
                }],
                threads: Vec::new(),
                fetched_at: Utc::now(),
                ..Default::default()
            },
        )
        .unwrap();
    ws.store
        .upsert_issue_cache(&IssueInfo {
            description_md: "Must return 42.".into(),
            acceptance_criteria_md: Some("- `v()` returns 42".into()),
            linked_docs: vec![LinkedDocument {
                title: "RFC-42".into(),
                url: "https://acme.atlassian.net/wiki/pages/42".into(),
                excerpt_md: Some("Canonical constant spec.".into()),
            }],
            fetched_at: Utc::now(),
            ..IssueInfo::new(
                glintdiff_core::issues::IssueId::from_legacy(
                    "atlassian-mcp",
                    "https://acme.atlassian.net/browse/PROJ-77",
                    "PROJ-77",
                    None,
                ),
                "PROJ-77",
                "atlassian-mcp",
                "https://acme.atlassian.net/browse/PROJ-77",
                "Return answer to everything",
                glintdiff_core::issues::state::jira_state(
                    Some("indeterminate"),
                    "In Progress",
                    None,
                ),
            )
        })
        .unwrap();

    let bin = env!("CARGO_BIN_EXE_glintdiff");

    // 1. Connect our built-in Rust McpClient (Stdio) to the real `glintdiff mcp` binary!
    let mut client = McpClient::connect(
        &McpServerConfig::Stdio {
            command: bin.to_string(),
            args: vec![
                "--repo".into(),
                dir.path().to_string_lossy().into_owned(),
                "mcp".into(),
            ],
            env: BTreeMap::new(),
        },
        dir.path(),
    )
    .expect("McpClient connects to glintdiff mcp");
    assert_eq!(client.server_info().name, "glintdiff-mcp");
    client.ping().expect("ping succeeds");

    let tools = client.list_tools().expect("list_tools");
    let tool_names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert!(tool_names.contains(&"get_review_summary"));
    assert!(tool_names.contains(&"list_open_comments"));
    assert!(tool_names.contains(&"reply_to_comment"));
    assert!(tool_names.contains(&"mark_comment_addressed"));
    assert!(!tool_names.iter().any(|n| n.contains("resolve")));

    let summary_val = client
        .call_tool("get_review_summary", serde_json::json!({}))
        .unwrap()
        .parse_json_value()
        .unwrap();
    assert_eq!(summary_val["pull_request"]["number"], 19);
    assert_eq!(summary_val["issues"][0]["key"], "PROJ-77");

    let comments_val = client
        .call_tool(
            "list_open_comments",
            serde_json::json!({ "path": "lib.rs" }),
        )
        .unwrap()
        .parse_json_value()
        .unwrap();
    assert_eq!(comments_val["comments"].as_array().unwrap().len(), 1);
    assert_eq!(comments_val["comments"][0]["hunk_hash"], "hash-1");

    client
        .call_tool(
            "mark_comment_addressed",
            serde_json::json!({
                "comment_id": comment.id,
                "reply": "Added doc comment explaining 42.",
                "author_name": "test-agent"
            }),
        )
        .unwrap();
    drop(client);

    // Verify comment became Addressed (never Resolved).
    let stored = ws.store.list_comments(ws.session.id, None).unwrap();
    assert_eq!(stored[0].state, CommentState::Addressed);
    assert_eq!(stored[0].replies.len(), 1);

    // 2. Verify `glintdiff summary --json` and `glintdiff sync --json` surface cached PR & Jira.
    let sum = Command::new(bin)
        .args(["--repo", dir.path().to_str().unwrap(), "summary", "--json"])
        .output()
        .unwrap();
    assert!(sum.status.success());
    let sum_json: serde_json::Value = serde_json::from_slice(&sum.stdout).unwrap();
    assert_eq!(sum_json["pull_request"]["number"], 19);
    assert_eq!(sum_json["issues"][0]["key"], "PROJ-77");

    // `sync` reads the settings: it gets none, not the ones of whoever runs the test.
    let sync = Command::new(bin)
        .args(["--repo", dir.path().to_str().unwrap(), "sync", "--json"])
        .env("HOME", dir.path())
        .env("GLINTDIFF_CONFIG", dir.path().join("no-config.toml"))
        .output()
        .unwrap();
    assert!(sync.status.success());
    let sync_json: serde_json::Value = serde_json::from_slice(&sync.stdout).unwrap();
    assert_eq!(sync_json["context"]["pull_request"]["number"], 19);
    assert_eq!(sync_json["context"]["issues"][0]["key"], "PROJ-77");
}

#[test]
fn ask_streams_an_answer_through_the_configured_openai_compatible_backend() {
    use glintdiff_core::assistant::testing::{MockReply, MockServer, sse_chat_body};
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-b", "main"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "init"]);
    git(dir.path(), &["checkout", "-b", "feat/ask"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 2 }\n").unwrap();

    let chunk = |delta: serde_json::Value, finish: Option<&str>| {
        json!({
            "id": "chatcmpl-1",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "mock-model",
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        })
    };
    let server = MockServer::start(vec![
        MockReply::sse(sse_chat_body(&[
            chunk(
                json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "get_file_diff", "arguments": "{\"path\":\"lib.rs\"}"}}]}),
                None,
            ),
            chunk(json!({}), Some("tool_calls")),
        ])),
        MockReply::sse(sse_chat_body(&[
            chunk(json!({"content": "The return value changed "}), None),
            chunk(json!({"content": "from 1 to 2 (lib.rs:1)."}), None),
            chunk(json!({}), Some("stop")),
        ])),
    ]);

    let config_path = dir.path().join("glintdiff-test-config.toml");
    std::fs::write(
        &config_path,
        format!(
            "[assistant]\nbackend = \"openai\"\n\n[assistant.openai]\nmodel = \"mock-model\"\nbase_url = \"{}/v1\"\n",
            server.url()
        ),
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_glintdiff");
    let out = Command::new(bin)
        .args([
            "--repo",
            dir.path().to_str().unwrap(),
            "ask",
            "--file",
            "lib.rs",
            "What",
            "changed?",
        ])
        .env("GLINTDIFF_CONFIG", &config_path)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stderr: {stderr}");
    assert_eq!(
        stdout.trim(),
        "The return value changed from 1 to 2 (lib.rs:1)."
    );
    assert!(stderr.contains("· get_file_diff lib.rs"), "{stderr}");

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let first = requests[0].json();
    let question = first["messages"][1]["content"].as_str().unwrap();
    assert!(question.contains("Branch: feat/ask"));
    assert!(question.contains("Focused file: lib.rs"));
    assert!(question.ends_with("What changed?"));
    // The second request carries the real diff back to the model as the tool result.
    let second = requests[1].json();
    let tool_result = second["messages"][3]["content"].as_str().unwrap();
    assert!(tool_result.starts_with("lib.rs [M]"), "{tool_result}");

    // With the assistant off, the command explains how to enable it instead of calling out.
    std::fs::write(&config_path, "").unwrap();
    let off = Command::new(bin)
        .args(["--repo", dir.path().to_str().unwrap(), "review"])
        .env("GLINTDIFF_CONFIG", &config_path)
        .output()
        .unwrap();
    assert!(!off.status.success());
    assert!(
        String::from_utf8_lossy(&off.stderr).contains("The review assistant is off"),
        "{}",
        String::from_utf8_lossy(&off.stderr)
    );
}

/// A branch with two commits after `main`: the first changes `lib.rs`, the second adds `other.rs`.
fn two_commit_branch() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-b", "main"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "init"]);
    git(dir.path(), &["checkout", "-b", "feat/switches"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 2 }\n").unwrap();
    git(dir.path(), &["commit", "-am", "return 2"]);
    std::fs::write(dir.path().join("other.rs"), "pub fn w() {}\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "add other"]);
    dir
}

/// A Mac that saved its settings before they moved to `~/.config`: the subcommands that read
/// the settings say on stderr where they live now, and no other output changes. On Linux a
/// directory under `Library` is nobody's and nothing is said.
///
/// Unix hosts only: there the configuration is found through `HOME`, which the test sets. On
/// Windows it is a system folder a test cannot redirect, so the commands would read the
/// settings of whoever runs it.
#[cfg(unix)]
#[test]
fn moved_settings_are_named_on_stderr_by_the_commands_that_read_them_and_nowhere_else() {
    const NOTE: &str = "note: Settings now live in ~/.config/glintdiff/config.toml; they are \
                        read from ~/Library/Application Support/glintdiff/config.toml until \
                        you change a setting (the old file is kept).";
    let dir = two_commit_branch();
    let home = tempfile::tempdir().unwrap();
    let old_dir = home.path().join("Library/Application Support/glintdiff");
    std::fs::create_dir_all(&old_dir).unwrap();
    let old_text = "[diff]\ncontext_lines = 7\n";
    std::fs::write(old_dir.join("config.toml"), old_text).unwrap();

    let run = |args: &[&str], envs: &[(&str, &Path)]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_glintdiff"));
        command
            .args(["--repo", dir.path().to_str().unwrap()])
            .args(args)
            .env("HOME", home.path())
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("GLINTDIFF_CONFIG")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_TOKEN");
        for (name, value) in envs {
            command.env(name, value);
        }
        let out = command.output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        (
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let notes = |stderr: &str| stderr.lines().filter(|l| l.starts_with("note:")).count();

    // `sync` reads the settings. The note is one line on stderr; stdout is still only JSON.
    let (stdout, stderr) = run(&["sync", "--json"], &[]);
    let json: serde_json::Value = serde_json::from_str(&stdout).expect("stdout is JSON");
    assert!(json.get("context").is_some(), "{stdout}");
    assert!(!stdout.contains("Settings now live"), "{stdout}");
    if cfg!(target_os = "macos") {
        assert_eq!(notes(&stderr), 1, "{stderr}");
        assert!(stderr.lines().any(|l| l == NOTE), "{stderr}");
    } else {
        assert_eq!(notes(&stderr), 0, "{stderr}");
    }

    // `autolink list` shows the patterns of the settings, so it says which file they are from.
    let (stdout, stderr) = run(&["autolink", "list", "--json"], &[]);
    assert_eq!(stdout.trim(), "[]");
    assert_eq!(notes(&stderr), usize::from(cfg!(target_os = "macos")));

    // The commands that show nothing of the settings say nothing, in any output format.
    for args in [
        &["summary"][..],
        &["summary", "--json"],
        &["export", "--format", "json"],
    ] {
        let (stdout, stderr) = run(args, &[]);
        assert!(!stdout.contains("Settings now live"), "{args:?}: {stdout}");
        assert_eq!(stderr, "", "{args:?}");
    }

    // A file named with `GLINTDIFF_CONFIG` is the whole answer: the old file is not read, so
    // there is nothing to say.
    let explicit = home.path().join("explicit.toml");
    let (_, stderr) = run(&["sync", "--json"], &[("GLINTDIFF_CONFIG", &explicit)]);
    assert_eq!(notes(&stderr), 0, "{stderr}");

    // `XDG_CONFIG_HOME` only moves the new location: with nothing there yet, the old file is
    // still the one read, and the note names the directory that was asked for.
    let xdg = tempfile::tempdir().unwrap();
    let (_, stderr) = run(&["sync", "--json"], &[("XDG_CONFIG_HOME", xdg.path())]);
    if cfg!(target_os = "macos") {
        assert_eq!(notes(&stderr), 1, "{stderr}");
        let new_file = xdg.path().join("glintdiff").join("config.toml");
        assert!(
            stderr.contains(&format!("Settings now live in {};", new_file.display())),
            "{stderr}"
        );
    } else {
        assert_eq!(notes(&stderr), 0, "{stderr}");
    }

    // Reading wrote nothing: no new directory, and the old file is as it was.
    assert!(!home.path().join(".config").exists());
    assert_eq!(std::fs::read_dir(xdg.path()).unwrap().count(), 0);
    assert_eq!(
        std::fs::read_to_string(old_dir.join("config.toml")).unwrap(),
        old_text
    );
}

#[test]
fn shared_switches_select_the_review_before_or_after_the_subcommand() {
    let dir = two_commit_branch();
    let repo = dir.path().to_str().unwrap();
    let bin = env!("CARGO_BIN_EXE_glintdiff");
    let summary = |args: &[&str]| -> serde_json::Value {
        let out = Command::new(bin).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    let branch = summary(&["--repo", repo, "summary", "--json"]);
    assert_eq!(branch["target"], "Branch + Working Tree");
    assert_eq!(branch["total_files"], 2);

    // The single-commit review holds only what that commit changed.
    for args in [
        [
            "--repo", repo, "--mode", "commit", "--commit", "HEAD~1", "summary", "--json",
        ],
        [
            "summary", "--json", "--repo", repo, "--commit", "HEAD~1", "--mode", "commit",
        ],
    ] {
        let commit = summary(&args);
        assert_eq!(commit["target"], "Commit HEAD~1", "{args:?}");
        assert_eq!(commit["total_files"], 1, "{args:?}");
        assert_eq!(commit["files"][0]["path"], "lib.rs", "{args:?}");
    }
}

#[test]
fn invalid_shared_switches_are_usage_errors() {
    let dir = two_commit_branch();
    let repo = dir.path().to_str().unwrap();
    let bin = env!("CARGO_BIN_EXE_glintdiff");
    for (args, message) in [
        (
            vec!["--repo", repo, "--mode", "bogus", "summary"],
            "error: invalid value 'bogus' for '--mode <MODE>'",
        ),
        (
            vec!["--repo", repo, "summary", "--mode"],
            "error: a value is required for '--mode <MODE>' but none was supplied",
        ),
        (
            vec!["--repo", repo, "--commit", "HEAD~1", "summary"],
            "error: '--commit <REV>' requires '--mode commit'",
        ),
        (
            vec!["--repo", repo, "--mode", "commit", "summary"],
            "error: '--mode commit' requires '--commit <REV>'",
        ),
    ] {
        let out = Command::new(bin).args(&args).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains(message), "{args:?}: {stderr}");
        assert!(
            stderr.contains("For more information, try '--help'."),
            "{args:?}: {stderr}"
        );
        assert!(out.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn help_lists_the_shared_switches() {
    let out = Command::new(env!("CARGO_BIN_EXE_glintdiff"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(out.status.success());
    let help = String::from_utf8(out.stdout).unwrap();
    for needle in [
        "--repo <PATH>",
        "--base <REF>",
        "--mode <MODE>",
        "--commit <REV>",
        "--theme <THEME>",
        "--pr <PR>",
        "- since-last-review:",
    ] {
        assert!(help.contains(needle), "{needle:?} missing from:\n{help}");
    }
    assert!(
        help.contains("Pull request to review without checking it out"),
        "{help}"
    );
    // The switch the apps hand an already fetched pull request to their MCP server with is
    // not part of the documented surface.
    assert!(!help.contains("--head"), "{help}");
}

#[test]
fn pr_conflicts_and_bad_references_are_usage_errors() {
    let dir = two_commit_branch();
    let repo = dir.path().to_str().unwrap();
    let bin = env!("CARGO_BIN_EXE_glintdiff");
    for (args, message) in [
        (
            vec!["--repo", repo, "--pr", "nope", "summary"],
            "error: invalid value 'nope' for '--pr <PR>': 'nope' is not a pull request: give its \
             number (123 or #123), owner/repo#123, or its URL",
        ),
        (
            vec![
                "--repo",
                repo,
                "--pr",
                "5",
                "--mode",
                "uncommitted",
                "summary",
            ],
            "error: '--pr <PR>' cannot be used with '--mode uncommitted': it is reviewed without \
             the working tree",
        ),
        (
            vec!["--repo", repo, "summary", "--pr", "5", "--mode", "commit"],
            "error: '--mode commit' requires '--commit <REV>'",
        ),
    ] {
        let out = Command::new(bin).args(&args).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains(message), "{args:?}: {stderr}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn pr_without_a_hosted_remote_says_what_is_missing() {
    let dir = two_commit_branch();
    let repo = dir.path().to_str().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_glintdiff"))
        .args(["--repo", repo, "--pr", "5", "summary"])
        .env("GLINTDIFF_CONFIG", dir.path().join("no-config.toml"))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "Cannot open pull request #5: this repository has no remote that points to a GitHub \
             repository. Add the repository's GitHub URL as a Git remote, then try again."
        ),
        "{stderr}"
    );
    assert!(out.stdout.is_empty());
}

/// End to end without the network: the pull request host is a GitHub MCP server on a local
/// port, and the Git remote, an SSH URL on a host that does not exist, is served from a local
/// bare repository by a stand-in `ssh`.
#[cfg(unix)]
mod pull_request_end_to_end {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use serde_json::{Value, json};

    use super::*;

    fn git_output(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Writes `body` to `dir/name` as an executable program, and returns its path.
    ///
    /// The body goes to a temporary file that is never run, and a child process copies it into
    /// place, so this process never holds a descriptor open for writing on the path Git runs.
    fn write_executable(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        let temporary = dir.join(format!(".{name}.tmp"));
        std::fs::write(&temporary, body).unwrap();
        let copied = Command::new("/bin/cp")
            .arg(&temporary)
            .arg(&path)
            .status()
            .unwrap();
        assert!(
            copied.success(),
            "copying {} failed: {copied}",
            temporary.display()
        );
        std::fs::remove_file(&temporary).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    struct Hosted {
        dir: tempfile::TempDir,
        clone: PathBuf,
        head_sha: String,
        base_sha: String,
    }

    /// `acme/app` on `github.example.com` with pull request #5 from a fork, and a clone of it
    /// that has `main` checked out with an uncommitted edit.
    fn hosted_repository() -> Hosted {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let bare = root.join("hosted/acme/app.git");
        let author = root.join("author");
        let clone = root.join("clone");
        std::fs::create_dir_all(&author).unwrap();
        std::fs::create_dir_all(bare.parent().unwrap()).unwrap();

        git_output(&author, &["init", "-b", "main"]);
        std::fs::write(author.join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
        git_output(&author, &["add", "."]);
        git_output(&author, &["commit", "-m", "init"]);
        let base_sha = git_output(&author, &["rev-parse", "HEAD"]);
        git_output(
            root,
            &["init", "--bare", "-b", "main", bare.to_str().unwrap()],
        );
        git_output(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        git_output(&author, &["push", bare.to_str().unwrap(), "main"]);
        git_output(
            root,
            &["clone", bare.to_str().unwrap(), clone.to_str().unwrap()],
        );

        git_output(&author, &["checkout", "-b", "contribution"]);
        std::fs::write(author.join("lib.rs"), "pub fn v() -> i32 { 5 }\n").unwrap();
        std::fs::write(author.join("added.rs"), "pub fn added() {}\n").unwrap();
        git_output(&author, &["add", "."]);
        git_output(&author, &["commit", "-m", "feat: five"]);
        let head_sha = git_output(&author, &["rev-parse", "HEAD"]);
        git_output(
            &author,
            &[
                "push",
                bare.to_str().unwrap(),
                "contribution:refs/pull/5/head",
            ],
        );

        // The clone knows the repository by its hosted URL.
        git_output(
            &clone,
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.example.com:acme/app.git",
            ],
        );
        std::fs::write(
            clone.join("lib.rs"),
            "pub fn v() -> i32 { 1 } // local edit\n",
        )
        .unwrap();

        // Stands in for `ssh`: runs the command Git asks for against the local repository.
        write_executable(
            root,
            "fake-ssh",
            "#!/bin/sh\n\
             [ \"$1\" = \"-G\" ] && exit 1\n\
             for last; do :; done\n\
             cd \"$FAKE_SSH_ROOT\" || exit 1\n\
             eval \"exec git upload-pack ${last#git-upload-pack}\"\n",
        );

        Hosted {
            dir,
            clone,
            head_sha,
            base_sha,
        }
    }

    /// A GitHub MCP server that knows pull request #5 of `acme/app`.
    fn serve_github_mcp(head_sha: &str, base_sha: &str) -> String {
        let pull_request = json!({
            "number": 5,
            "title": "feat: five",
            "body": "Returns five.",
            "state": "open",
            "draft": false,
            "merged": false,
            "html_url": "https://github.example.com/acme/app/pull/5",
            "head": {"ref": "contribution", "sha": head_sha, "repo": {"full_name": "contributor/app"}},
            "base": {"ref": "main", "sha": base_sha, "repo": {"full_name": "acme/app"}}
        })
        .to_string();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 16384];
                let n = stream.read(&mut buf).unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
                let body = raw.split("\r\n\r\n").nth(1).unwrap_or("");
                let req: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                let reply = match (req.get("id"), req.get("method").and_then(Value::as_str)) {
                    (Some(id), Some(method)) => {
                        let result = match method {
                            "initialize" => json!({
                                "protocolVersion": "2025-03-26",
                                "capabilities": {"tools": {}},
                                "serverInfo": {"name": "github-mcp-server"}
                            }),
                            "tools/list" => json!({"tools": [{"name": "pull_request_read"}]}),
                            "tools/call" => {
                                let args = &req["params"]["arguments"];
                                let known = args["owner"] == "acme"
                                    && args["repo"] == "app"
                                    && args["pullNumber"] == 5;
                                match args["method"].as_str() {
                                    Some("get") if known => {
                                        json!({"content": [{"type": "text", "text": pull_request}]})
                                    }
                                    Some("get") => json!({
                                        "isError": true,
                                        "content": [{"type": "text", "text":
                                            "failed to get pull request: GET https://api.github.com/repos/acme/app/pulls/99: 404 Not Found []"}]
                                    }),
                                    _ => json!({"content": [{"type": "text", "text": "{}"}]}),
                                }
                            }
                            _ => json!({}),
                        };
                        json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
                    }
                    _ => String::new(),
                };
                let status = if reply.is_empty() {
                    "202 Accepted"
                } else {
                    "200 OK"
                };
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    )
                    .as_bytes(),
                );
            }
        });
        url
    }

    #[test]
    fn pr_reviews_a_pull_request_by_number_or_url_without_touching_the_checkout() {
        let hosted = hosted_repository();
        let root = hosted.dir.path();
        let repo = hosted.clone.to_str().unwrap();
        let config = root.join("config.toml");
        std::fs::write(
            &config,
            format!(
                "[github]\nbackend = \"mcp\"\nmcp_server = \"github\"\n\n\
                 [mcp_servers.github]\ntransport = \"streamable_http\"\nurl = \"{}\"\n",
                serve_github_mcp(&hosted.head_sha, &hosted.base_sha)
            ),
        )
        .unwrap();
        let glintdiff = |args: &[&str]| {
            Command::new(env!("CARGO_BIN_EXE_glintdiff"))
                .args(args)
                .env("GLINTDIFF_CONFIG", &config)
                .env("GIT_SSH_COMMAND", root.join("fake-ssh"))
                .env("FAKE_SSH_ROOT", root.join("hosted"))
                .output()
                .unwrap()
        };
        let checkout_state = || {
            [
                git_output(&hosted.clone, &["symbolic-ref", "HEAD"]),
                git_output(&hosted.clone, &["rev-parse", "HEAD"]),
                git_output(&hosted.clone, &["status", "--porcelain"]),
                git_output(
                    &hosted.clone,
                    &[
                        "for-each-ref",
                        "--format=%(refname) %(objectname)",
                        "refs/heads",
                        "refs/remotes",
                        "refs/tags",
                    ],
                ),
                std::fs::read_to_string(hosted.clone.join("lib.rs")).unwrap(),
            ]
        };
        let before = checkout_state();

        // By number, and by URL with a trailing path: the same review.
        for reference in ["5", "https://github.example.com/acme/app/pull/5/files"] {
            let out = glintdiff(&["--repo", repo, "--pr", reference, "summary", "--json"]);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{reference}: {stderr}");
            assert!(stderr.contains("Fetching pull request"), "{stderr}");
            assert!(
                stderr.contains("Reviewing PR #5 from a fork: feat: five [open]"),
                "{stderr}"
            );
            // stdout is the JSON alone.
            let summary: Value = serde_json::from_slice(&out.stdout).unwrap();
            // The branch of the review is the pull request's head branch, never its name.
            assert_eq!(summary["branch"], "contribution", "{reference}");
            assert_eq!(summary["base_ref"], "main");
            assert_eq!(summary["target"], "Pull Request #5");
            assert_eq!(summary["total_files"], 2);
            assert_eq!(summary["files"][0]["path"], "added.rs");
            assert_eq!(summary["files"][1]["path"], "lib.rs");
            assert_eq!(summary["pull_request"]["number"], 5);
            assert_eq!(summary["pull_request"]["title"], "feat: five");
        }
        assert_eq!(
            git_output(
                &hosted.clone,
                &["rev-parse", "refs/glintdiff/pr/origin/5/head"]
            ),
            hosted.head_sha
        );
        assert_eq!(checkout_state(), before);

        // The export is of the pull request, too.
        let out = glintdiff(&["--repo", repo, "--pr", "acme/app#5", "export"]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let export = String::from_utf8_lossy(&out.stdout);
        assert!(
            export.contains("# GlintDiff Review — `PR #5 (origin)`"),
            "{export}"
        );
        let out = glintdiff(&["--repo", repo, "--pr", "5", "export", "--format", "json"]);
        let json: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(json["branch"], "contribution");
        assert_eq!(json["pull_request"]["number"], 5);
        assert_eq!(
            json["pull_request"]["url"],
            "https://github.example.com/acme/app/pull/5"
        );
        let out = glintdiff(&[
            "--repo",
            repo,
            "--pr",
            "5",
            "export",
            "--format",
            "ai-prompt",
        ]);
        let prompt = String::from_utf8_lossy(&out.stdout);
        assert!(
            prompt.contains("review feedback on pull request #5 (base `main`)"),
            "{prompt}"
        );

        // The MCP server the apps start for a fetched pull request needs no host: `--head`
        // names the fetched head, and a config with no GitHub server proves nothing is asked.
        let offline = root.join("offline.toml");
        std::fs::write(&offline, "").unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_glintdiff"))
            .args([
                "--repo",
                repo,
                "--head",
                "refs/glintdiff/pr/origin/5/head",
                "summary",
                "--json",
            ])
            .env("GLINTDIFF_CONFIG", &offline)
            .env("GIT_SSH_COMMAND", "false")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let summary: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(summary["branch"], "contribution");
        assert_eq!(summary["total_files"], 2);

        // A pull request of another repository is refused, naming both repositories.
        let out = glintdiff(&[
            "--repo",
            repo,
            "--pr",
            "https://github.com/someone/else/pull/5",
            "summary",
        ]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains(
                "Pull request https://github.com/someone/else/pull/5 belongs to \
                 github.com/someone/else, but this repository is github.example.com/acme/app \
                 (remote 'origin')."
            ),
            "{stderr}"
        );

        // A number the host does not know.
        let out = glintdiff(&["--repo", repo, "--pr", "99", "summary"]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains("PR #99 was not found in acme/app."),
            "{stderr}"
        );

        assert_eq!(checkout_state(), before);
    }

    #[test]
    fn a_fetch_git_cannot_authenticate_is_reported_and_never_prompts() {
        let hosted = hosted_repository();
        let root = hosted.dir.path();
        let config = root.join("config.toml");
        std::fs::write(
            &config,
            format!(
                "[github]\nbackend = \"mcp\"\n\n[mcp_servers.github]\n\
                 transport = \"streamable_http\"\nurl = \"{}\"\n",
                serve_github_mcp(&hosted.head_sha, &hosted.base_sha)
            ),
        )
        .unwrap();
        // An `ssh` that is refused, as with a key the host does not accept. It notes how it was
        // started: what Git and its helpers would consult before asking a person for anything.
        let seen = root.join("ssh-environment");
        let denied = write_executable(
            root,
            "denied-ssh",
            &format!(
                "#!/bin/sh\n[ \"$1\" = \"-G\" ] && exit 1\n\
                 printf 'prompt=%s askpass=%s ssh_askpass=%s gcm=%s\\n' \
                 \"$GIT_TERMINAL_PROMPT\" \"$GIT_ASKPASS\" \"$SSH_ASKPASS\" \"$GCM_INTERACTIVE\" \
                 > '{}'\n\
                 echo 'git@github.example.com: Permission denied (publickey).' >&2\nexit 255\n",
                seen.display()
            ),
        );

        let out = Command::new(env!("CARGO_BIN_EXE_glintdiff"))
            .args([
                "--repo",
                hosted.clone.to_str().unwrap(),
                "--pr",
                "5",
                "summary",
            ])
            .env("GLINTDIFF_CONFIG", &config)
            .env("GIT_SSH_COMMAND", &denied)
            // A user's own askpass helpers would put up a dialog: they must not reach Git.
            .env("GIT_ASKPASS", "/usr/bin/false")
            .env("SSH_ASKPASS", "/usr/bin/false")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains("Git could not sign in to the remote 'origin' to fetch PR #5."),
            "{stderr}"
        );
        assert!(stderr.contains("Permission denied (publickey)"), "{stderr}");
        // Terminal prompts off, askpass helpers cleared, credential manager told not to ask.
        assert_eq!(
            std::fs::read_to_string(&seen).unwrap().trim(),
            "prompt=0 askpass= ssh_askpass= gcm=never"
        );
        assert!(
            git_output(&hosted.clone, &["for-each-ref", "refs/glintdiff/"]).is_empty(),
            "nothing is left behind"
        );
    }
}

/// Runs `glintdiff --repo <dir> <args>` and returns (success, stdout, stderr).
fn run(dir: &Path, args: &[&str]) -> (bool, String, String) {
    run_with_config(dir, &dir.join(".config/glintdiff/config.toml"), args)
}

/// [`run`] with the settings of `config`, which more than one repository can share.
fn run_with_config(dir: &Path, config: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_glintdiff"))
        .args(["--repo", dir.to_str().unwrap()])
        .args(args)
        // No real credentials or config: nothing here may reach the network.
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir.join(".config"))
        .env("GLINTDIFF_CONFIG", config)
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// On `feature/proj-1234-fix-login`, with a GitHub remote and one commit whose subject mentions
/// `UTF-8` and whose body says `Fixes #37`.
fn issue_branch() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-b", "main"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "init"]);
    git(
        dir.path(),
        &["remote", "add", "origin", "git@github.com:acme/widgets.git"],
    );
    git(
        dir.path(),
        &["checkout", "-b", "feature/proj-1234-fix-login"],
    );
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 2 }\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(
        dir.path(),
        &["commit", "-m", "Decode UTF-8 input", "-m", "Fixes #37"],
    );
    dir
}

const PROJ_TEMPLATE: &str = "https://jira.example.com/browse/PROJ-<num>";

#[test]
fn autolink_add_list_and_remove_work_offline() {
    let dir = issue_branch();
    let repo = dir.path();

    let (ok, out, _) = run(repo, &["autolink", "list"]);
    assert!(
        ok && out.contains("No autolink patterns are stored"),
        "{out}"
    );

    let (ok, out, err) = run(repo, &["autolink", "add", "PROJ-", PROJ_TEMPLATE]);
    assert!(ok, "{err}");
    assert_eq!(
        out.trim(),
        format!("Added autolink PROJ- -> {PROJ_TEMPLATE}")
    );
    let (_, out, _) = run(repo, &["autolink", "add", "PROJ-", PROJ_TEMPLATE]);
    assert!(out.starts_with("Already stored:"), "{out}");
    let (_, out, _) = run(
        repo,
        &[
            "autolink",
            "add",
            "proj-",
            "https://jira.example.com/i/<num>",
            "--alphanumeric",
        ],
    );
    assert!(out.starts_with("Updated autolink proj-"), "{out}");

    let (ok, out, _) = run(repo, &["autolink", "list"]);
    assert!(ok);
    assert!(
        out.contains("PREFIX") && out.contains("URL TEMPLATE"),
        "{out}"
    );
    assert!(
        out.contains("proj-") && out.contains("alphanumeric") && out.contains("/i/<num>"),
        "{out}"
    );
    let (_, out, _) = run(repo, &["autolink", "list", "--json"]);
    let listed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        listed,
        serde_json::json!([{
            "key_prefix": "proj-",
            "url_template": "https://jira.example.com/i/<num>",
            "is_alphanumeric": true,
            "source": "repository",
            "counts": true,
            "note": null
        }])
    );

    // A pattern that fails validation is refused and nothing is stored.
    for bad in [
        ["autolink", "add", "X-", "javascript:alert(<num>)"],
        [
            "autolink",
            "add",
            "X-",
            "https://x.example.com/no-placeholder",
        ],
        ["autolink", "add", "X Y", "https://x.example.com/<num>"],
    ] {
        let (ok, _, err) = run(repo, &bad);
        assert!(!ok && err.contains("autolink 'X"), "{bad:?}: {err}");
    }

    let (ok, out, _) = run(repo, &["autolink", "remove", "PROJ-"]);
    assert!(ok && out.contains("Removed autolink PROJ-"), "{out}");
    let (ok, _, err) = run(repo, &["autolink", "remove", "PROJ-"]);
    assert!(
        !ok && err.contains("no autolink with the prefix 'PROJ-'"),
        "{err}"
    );
    let (_, out, _) = run(repo, &["autolink", "list", "--json"]);
    assert_eq!(out.trim(), "[]");
}

#[test]
fn a_pattern_for_all_repositories_links_in_each_and_says_where_it_comes_from() {
    use std::io::Write;

    let settings = tempfile::tempdir().unwrap();
    let file = settings.path().join("config.toml");
    std::fs::write(&file, "# mine\n[diff]\ncontext_lines = 5 # wide\n").unwrap();
    let run = |dir: &Path, args: &[&str]| run_with_config(dir, &file, args);
    let nowhere = tempfile::tempdir().unwrap();

    // Outside a repository.
    let (ok, out, err) = run(
        nowhere.path(),
        &[
            "autolink",
            "add",
            "PROJ-",
            PROJ_TEMPLATE,
            "--all-repositories",
        ],
    );
    assert!(ok, "{err}");
    assert_eq!(
        out.trim(),
        format!("Added autolink PROJ- -> {PROJ_TEMPLATE} for all repositories")
    );
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(
        text.starts_with("# mine\n[diff]\ncontext_lines = 5 # wide\n"),
        "{text}"
    );
    let (ok, out, _) = run(nowhere.path(), &["autolink", "list", "--all-repositories"]);
    assert!(
        ok && out.contains("PROJ-") && out.contains("all repositories"),
        "{out}"
    );

    let (first, second) = (issue_branch(), issue_branch());
    for repo in [first.path(), second.path()] {
        let (_, out, _) = run(repo, &["issue"]);
        assert!(
            out.contains("https://jira.example.com/browse/PROJ-1234"),
            "{out}"
        );
    }

    // An agent reads the same links from the MCP server.
    let mut server = Command::new(env!("CARGO_BIN_EXE_glintdiff"))
        .args(["--repo", second.path().to_str().unwrap(), "mcp"])
        .env("HOME", settings.path())
        .env("GLINTDIFF_CONFIG", &file)
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let call = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_pr_and_issue_context","arguments":{}}}"#;
    writeln!(server.stdin.take().unwrap(), "{call}").unwrap();
    let answer = server.wait_with_output().unwrap();
    let answer = String::from_utf8_lossy(&answer.stdout);
    assert!(
        answer.contains("https://jira.example.com/browse/PROJ-1234"),
        "{answer}"
    );

    // One made for a repository counts there, and only there.
    let own = "https://own.example.com/<num>";
    run(first.path(), &["autolink", "add", "proj-", own]);
    let (_, out, _) = run(first.path(), &["issue"]);
    assert!(out.contains("https://own.example.com/1234"), "{out}");
    let (_, out, _) = run(second.path(), &["issue"]);
    assert!(
        out.contains("https://jira.example.com/browse/PROJ-1234"),
        "{out}"
    );
    let (_, out, _) = run(first.path(), &["autolink", "list"]);
    assert!(
        out.contains("this repository")
            && out.contains("Not used here: this repository has a pattern of its own"),
        "{out}"
    );
    let (_, out, _) = run(first.path(), &["autolink", "list", "--json"]);
    let listed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(listed[0]["source"], "repository");
    assert_eq!(listed[1]["source"], "all_repositories");
    assert_eq!(listed[1]["counts"], false);

    // Removing says which of the two is meant.
    let (ok, _, err) = run(second.path(), &["autolink", "remove", "PROJ-"]);
    assert!(!ok && err.contains("stored for this repository"), "{err}");
    let saved = second.path().join("autolinks.json");
    std::fs::write(
        &saved,
        r#"[{"key_prefix":"T-","url_template":"https://t.example.com/<num>"}]"#,
    )
    .unwrap();
    let (ok, out, err) = run(
        nowhere.path(),
        &[
            "autolink",
            "import",
            saved.to_str().unwrap(),
            "--replace",
            "--all-repositories",
        ],
    );
    assert!(
        ok && out.contains("1 added, 0 updated, 0 unchanged, 1 removed"),
        "{out}{err}"
    );
    let (ok, _, _) = run(
        nowhere.path(),
        &["autolink", "remove", "t-", "--all-repositories"],
    );
    assert!(ok);
    let (ok, _, err) = run(
        nowhere.path(),
        &["autolink", "remove", "T-", "--all-repositories"],
    );
    assert!(!ok && err.contains("for all repositories"), "{err}");
    let (ok, _, err) = run(
        nowhere.path(),
        &[
            "autolink",
            "add",
            "X-",
            "ftp://x/<num>",
            "--all-repositories",
        ],
    );
    assert!(!ok && err.contains("autolink 'X-'"), "{err}");
}

#[test]
fn autolink_import_reads_a_recorded_github_response() {
    let dir = issue_branch();
    let repo = dir.path();
    // What `GET /repos/{owner}/{repo}/autolinks` returns.
    let recorded = r#"[
      {"id": 5501, "key_prefix": "PROJ-", "url_template": "https://jira.example.com/browse/PROJ-<num>", "is_alphanumeric": false},
      {"id": 5502, "key_prefix": "TICKET-", "url_template": "https://tickets.example.com/t/<num>", "is_alphanumeric": true}
    ]"#;
    let file = repo.join("autolinks.json");
    std::fs::write(&file, recorded).unwrap();
    run(
        repo,
        &["autolink", "add", "OLD-", "https://old.example.com/<num>"],
    );

    let (ok, out, err) = run(repo, &["autolink", "import", file.to_str().unwrap()]);
    assert!(ok, "{err}");
    assert!(
        out.contains("Imported 2 autolinks from")
            && out.contains("2 added, 0 updated, 0 unchanged, 0 removed"),
        "{out}"
    );
    let (ok, out, _) = run(
        repo,
        &["autolink", "import", file.to_str().unwrap(), "--replace"],
    );
    assert!(
        ok && out.contains("0 added, 0 updated, 2 unchanged, 1 removed"),
        "{out}"
    );

    // An invalid entry stops the whole import.
    std::fs::write(
        &file,
        r#"[{"key_prefix":"BAD-","url_template":"ftp://x.example.com/<num>"}]"#,
    )
    .unwrap();
    let (ok, _, err) = run(
        repo,
        &["autolink", "import", file.to_str().unwrap(), "--replace"],
    );
    assert!(!ok && err.contains("BAD-"), "{err}");
    let (_, out, _) = run(repo, &["autolink", "list", "--json"]);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // A source must be named, and only one.
    let (ok, _, err) = run(repo, &["autolink", "import"]);
    assert!(!ok && err.contains("<FILE>"), "{err}");
    let (ok, _, _) = run(
        repo,
        &["autolink", "import", file.to_str().unwrap(), "--github"],
    );
    assert!(!ok);
}

#[test]
fn autolink_import_from_github_needs_a_remote() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-b", "main"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() {}\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "init"]);
    let (ok, _, err) = run(dir.path(), &["autolink", "import", "--github"]);
    assert!(!ok && err.contains("no Git remote"), "{err}");

    // A remote that is not GitHub is refused before any request: credentials stay home.
    git(
        dir.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://gitlab.com/acme/widgets.git",
        ],
    );
    let (ok, _, err) = run(dir.path(), &["autolink", "import", "--github"]);
    assert!(!ok && err.contains("is not on GitHub"), "{err}");
    let (_, out, _) = run(dir.path(), &["autolink", "list", "--json"]);
    assert_eq!(out.trim(), "[]");
}

#[test]
fn summary_and_export_link_the_deduced_issue_and_name_its_source() {
    let dir = issue_branch();
    let repo = dir.path();

    // No configuration: the GitHub number in the commit body resolves from the remote, and is
    // the issue because the message says so. What only looks like a key never is.
    let (_, out, _) = run(repo, &["issue"]);
    assert!(
        out.contains(
            "Issue: #37  https://github.com/acme/widgets/issues/37  (from the commit message)"
        ),
        "{out}"
    );
    assert!(out.contains("UTF-8"), "{out}");

    run(repo, &["autolink", "add", "PROJ-", PROJ_TEMPLATE]);
    let (ok, out, err) = run(repo, &["summary"]);
    assert!(ok, "{err}");
    assert!(
        out.contains(
            "Issue: PROJ-1234  https://jira.example.com/browse/PROJ-1234  (from the branch name)"
        ),
        "{out}"
    );
    assert!(
        out.contains("Related: #37  https://github.com/acme/widgets/issues/37  (commit message)"),
        "{out}"
    );
    // With a pattern stored, `UTF-8` in the commit subject is not an issue.
    assert!(!out.contains("UTF-8"), "{out}");

    let (_, out, _) = run(repo, &["summary", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["primary_issue"]["key"], "PROJ-1234");
    assert_eq!(
        json["primary_issue"]["sources"],
        serde_json::json!(["branch"])
    );
    assert_eq!(json["issue_keys"], serde_json::json!(["PROJ-1234", "#37"]));
    assert_eq!(
        json["references"][1]["url"],
        "https://github.com/acme/widgets/issues/37"
    );

    let (_, md, _) = run(repo, &["export"]);
    assert!(
        md.contains(
            "- **Issue:** [PROJ-1234](https://jira.example.com/browse/PROJ-1234) \
             (from the branch name)"
        ),
        "{md}"
    );
    assert!(
        md.contains("- **Related:** [#37](https://github.com/acme/widgets/issues/37)"),
        "{md}"
    );
    let (_, out, _) = run(repo, &["export", "--format", "json"]);
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        json["primary_issue"]["url"],
        "https://jira.example.com/browse/PROJ-1234"
    );
    assert_eq!(
        json["references"][1]["sources"],
        serde_json::json!(["commit_body"])
    );
}

#[test]
fn export_writes_a_plain_comment_without_a_prefix_and_a_blocking_one_with_it() {
    let dir = issue_branch();
    let repo = dir.path();
    let ws = ReviewWorkspace::open(repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    for (label, blocking, body) in [
        ("comment", false, "Reads well."),
        ("comment", true, "Wait for the release."),
        ("nit", false, "Trailing space."),
    ] {
        ws.store
            .add_comment(&NewComment {
                session_id: ws.session.id,
                path: Some("lib.rs".into()),
                anchor_kind: AnchorKind::Line,
                side: DiffSide::New,
                start_line: Some(1),
                end_line: Some(1),
                hunk_hash: None,
                label: label.into(),
                blocking,
                body: body.into(),
                snippet: None,
            })
            .unwrap();
    }

    let (ok, md, err) = run(repo, &["export"]);
    assert!(ok, "{err}");
    assert!(md.contains("- (open) "), "{md}");
    assert!(md.contains(" — Reads well.\n"), "{md}");
    assert!(!md.contains("**comment:**"), "{md}");
    assert!(md.contains("- **comment (blocking):** (open) "), "{md}");
    assert!(md.contains("- **nit:** (open) "), "{md}");

    let (_, out, _) = run(repo, &["export", "--format", "json"]);
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    let plain = json["comments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["body"] == "Reads well.")
        .unwrap();
    assert_eq!(plain["label"], "comment");
    assert_eq!(plain["blocking"], false);
}

/// A branch that bumps one submodule, removes another and replaces a file by a third.
/// Pointers are index entries of mode 160000; no submodule is cloned and the ids exist nowhere.
fn submodule_branch() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let gitlink = |path: &str, id: &str| {
        let info = format!("160000,{id},{path}");
        git(repo, &["update-index", "--add", "--cacheinfo", &info]);
    };
    git(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    std::fs::write(repo.join("tool"), "#!/bin/sh\n").unwrap();
    git(repo, &["add", "."]);
    gitlink("vendor/dep", &"1".repeat(40));
    gitlink("vendor/gone", &"1".repeat(40));
    git(repo, &["commit", "-m", "init"]);
    git(repo, &["checkout", "-b", "feat/deps"]);
    std::fs::write(repo.join("lib.rs"), "pub fn v() -> i32 { 2 }\n").unwrap();
    git(repo, &["add", "lib.rs"]);
    gitlink("vendor/dep", &"2".repeat(40));
    git(repo, &["update-index", "--force-remove", "vendor/gone"]);
    std::fs::remove_file(repo.join("tool")).unwrap();
    git(repo, &["update-index", "--force-remove", "tool"]);
    gitlink("tool", &"3".repeat(40));
    git(repo, &["commit", "-m", "deps"]);
    dir
}

#[test]
fn summary_export_and_the_review_tools_list_submodule_pointers() {
    let dir = submodule_branch();
    let repo = dir.path();
    let (old, new) = ("1".repeat(40), "2".repeat(40));

    // The same rows whichever way the branch is listed: with the working tree, committed
    // only, and as the one commit.
    for mode in [
        &[][..],
        &["--mode", "committed"][..],
        &["--mode", "commit", "--commit", "HEAD"][..],
    ] {
        let (ok, out, err) = run(repo, &[mode, &["summary"][..]].concat());
        assert!(ok, "{err}");
        let rows: Vec<&str> = out.lines().filter(|l| l.starts_with("  [")).collect();
        let row = |path: &str| {
            let found = rows.iter().find(|l| l.contains(&format!(" {path} ")));
            found.unwrap_or_else(|| panic!("no row for {path} in\n{out}"))
        };
        assert_eq!(rows.len(), 4, "{out}");
        assert!(row("lib.rs").trim_end().ends_with("+1 -1"), "{out}");
        assert!(row("vendor/dep").contains("] S Config & Build"), "{out}");
        assert!(
            row("vendor/dep")
                .trim_end()
                .ends_with("submodule bumped 1111111..2222222"),
            "{out}"
        );
        assert!(
            row("vendor/gone")
                .trim_end()
                .ends_with("submodule removed (was 1111111)"),
            "{out}"
        );
        // One row for the path that changed from a file to a submodule, naming both.
        assert!(row("tool").contains("] D "), "{out}");
        assert!(
            row("tool")
                .trim_end()
                .ends_with("+0 -1 (file deleted, submodule added at 3333333)"),
            "{out}"
        );
    }

    let (ok, out, err) = run(repo, &["summary", "--json"]);
    assert!(ok, "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["total_files"], 4);
    let file = |path: &str| {
        let files = json["files"].as_array().unwrap();
        files.iter().find(|f| f["path"] == path).unwrap().clone()
    };
    assert!(file("lib.rs").get("submodule").is_none());
    assert_eq!(file("vendor/dep")["kind"], "S");
    assert_eq!(file("vendor/dep")["bucket"], "Config & Build");
    assert_eq!(file("vendor/dep")["submodule"]["old_commit"], old);
    assert_eq!(file("vendor/dep")["submodule"]["new_commit"], new);
    assert!(file("vendor/gone")["submodule"]["new_commit"].is_null());
    assert_eq!(file("tool")["kind"], "D");
    assert_eq!(
        file("tool")["submodule"]["summary"],
        "file deleted, submodule added at 3333333"
    );

    // Every export format carries the rows.
    for format in ["markdown", "ai-prompt"] {
        let (ok, out, err) = run(repo, &["export", "--format", format]);
        assert!(ok, "{err}");
        assert!(
            out.contains(
                "### Submodules\n\n\
                 - `tool` [unreviewed] (+0 / -1, file deleted, submodule added at 3333333)\n\
                 - `vendor/dep` [unreviewed] (submodule bumped 1111111..2222222)\n\
                 - `vendor/gone` [unreviewed] (submodule removed (was 1111111))\n"
            ),
            "{out}"
        );
    }
    let (ok, out, err) = run(repo, &["export", "--format", "json"]);
    assert!(ok, "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    let dep = &json["files"].as_array().unwrap()[2];
    assert_eq!(dep["path"], "vendor/dep");
    assert_eq!(dep["kind"], "S");
    assert_eq!(dep["submodule"]["old_commit"], old);
    assert_eq!(dep["submodule"]["new_commit"], new);

    // `glintdiff mcp` serves the same rows to an agent, and the pointer as its "diff".
    let mut child = Command::new(env!("CARGO_BIN_EXE_glintdiff"))
        .args(["--repo", repo.to_str().unwrap(), "mcp"])
        .env("HOME", repo)
        .env("XDG_CONFIG_HOME", repo.join(".config"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().unwrap();
        for (id, name, arguments) in [
            (1, "get_review_summary", serde_json::json!({})),
            (
                2,
                "get_file_diff",
                serde_json::json!({"path": "vendor/dep"}),
            ),
        ] {
            let request = serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {"name": name, "arguments": arguments}
            });
            writeln!(stdin, "{request}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let responses: Vec<serde_json::Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let text = |i: usize| {
        responses[i]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
    };
    let summary: serde_json::Value = serde_json::from_str(text(0)).unwrap();
    let dep = summary["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "vendor/dep")
        .unwrap();
    assert_eq!(dep["kind"], "S");
    assert_eq!(
        dep["submodule"]["summary"],
        "submodule bumped 1111111..2222222"
    );
    assert!(text(1).starts_with("vendor/dep [S] +0 -0"), "{}", text(1));
    assert!(text(1).contains(&format!("Was: {old}")), "{}", text(1));
    assert!(text(1).contains(&format!("Now: {new}")), "{}", text(1));
}

#[test]
fn the_primary_issue_can_be_pinned_cleared_and_deduced_again() {
    let dir = issue_branch();
    let repo = dir.path();
    run(repo, &["autolink", "add", "PROJ-", PROJ_TEMPLATE]);

    let (ok, out, err) = run(repo, &["issue", "pin", "#37"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("Issue: #37  https://github.com/acme/widgets/issues/37  (pinned by you)"),
        "{out}"
    );
    assert!(out.contains("Related: PROJ-1234"), "{out}");
    // A separate process later still sees the pin.
    let (_, out, _) = run(repo, &["summary"]);
    assert!(
        out.contains("Issue: #37") && out.contains("(pinned by you)"),
        "{out}"
    );

    // A key no commit mentions gets its link from the pattern, in the pattern's spelling.
    let (_, out, _) = run(repo, &["issue", "pin", "proj-9"]);
    assert!(
        out.contains("Issue: PROJ-9  https://jira.example.com/browse/PROJ-9  (pinned by you)"),
        "{out}"
    );
    // A key nothing recognises is kept as plain text: no guessed link.
    let (_, out, _) = run(repo, &["issue", "pin", "WHATEVER-1"]);
    assert!(out.contains("Issue: WHATEVER-1  (pinned by you)"), "{out}");

    let (_, out, _) = run(repo, &["issue", "clear"]);
    assert!(out.contains("Issue: none (cleared by you)"), "{out}");
    let (_, out, _) = run(repo, &["issue", "show", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(json["primary_issue"].is_null());
    assert_eq!(json["issue_pin"]["mode"], "cleared");

    let (_, out, _) = run(repo, &["issue", "auto"]);
    assert!(
        out.contains("Issue: PROJ-1234") && out.contains("(from the branch name)"),
        "{out}"
    );
}

#[test]
fn queue_reads_its_switches_before_any_repository_inside_one_or_not() {
    let repo = two_commit_branch();
    let outside = tempfile::tempdir().unwrap();
    let bin = env!("CARGO_BIN_EXE_glintdiff");
    for dir in [repo.path(), outside.path()] {
        // A switch that picks what to review is refused: the queue picks it.
        let out = Command::new(bin)
            .args(["queue", "--pr", "5"])
            .current_dir(dir)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{dir:?}: {stderr}");
        assert!(
            stderr.contains(
                "error: 'queue' cannot be used with '--pr <PR>': the queue picks the repository \
                 and the pull request"
            ),
            "{dir:?}: {stderr}"
        );
        assert!(out.stdout.is_empty());

        let out = Command::new(bin)
            .args(["queue", "--help"])
            .current_dir(dir)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{dir:?}: {out:?}");
        assert!(stdout.contains("Review Queue"), "{stdout}");
    }
}

#[test]
fn view_opens_an_interactive_app_and_no_subcommand_takes_it() {
    let dir = tempfile::tempdir().unwrap();
    let bin = env!("CARGO_BIN_EXE_glintdiff");
    for command in ["summary", "mcp"] {
        let out = Command::new(bin)
            .args(["--view", "repo", command])
            .current_dir(dir.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{command}: {stderr}");
        assert!(
            stderr.contains(
                "error: '--view <VIEW>' can only be used when the terminal app opens: this \
                 command is not one"
            ),
            "{command}: {stderr}"
        );
        assert!(out.stdout.is_empty());
    }

    // The queue refuses it too, before it looks at any repository.
    let out = Command::new(bin)
        .args(["queue", "--view", "repo"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("unexpected argument '--view' found")
            || stderr.contains("'queue' cannot be used with '--view <VIEW>'"),
        "{stderr}"
    );
}

/// The shared switches, parsed by the real clap definition, as the binaries do.
#[derive(clap::Parser)]
struct SharedReview {
    #[command(flatten)]
    review: glintdiff_core::cli_args::ReviewArgs,
}

#[test]
fn the_agents_command_reopens_a_comparisons_own_session_and_base() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-b", "main"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "init"]);
    git(dir.path(), &["branch", "feat/linked"]);

    let target = DiffTarget::Range {
        base: "main".into(),
        head: "feat/linked".into(),
        name: Some("feat/linked (worktree linked)".into()),
        part: glintdiff_core::review_scope::RangePart::All,
    };
    let original = ReviewWorkspace::open(dir.path(), None, target.clone()).unwrap();
    let bin = env!("CARGO_BIN_EXE_glintdiff");
    let cmd = glintdiff_core::assistant::runner::mcp_server_command(
        Path::new(bin),
        dir.path(),
        None,
        &target,
        "mcp",
    );
    assert_eq!(cmd.last().map(String::as_str), Some("mcp"));
    let args = &cmd[..cmd.len() - 1];
    let parsed = <SharedReview as clap::Parser>::try_parse_from(args).expect("the emitted command");
    let selection = parsed.review.selection().expect("a usable selection");
    let DiffTarget::Range { head, name, .. } = &selection.target else {
        panic!("expected a range, got {:?}", selection.target);
    };
    assert_eq!(head, "feat/linked");
    assert_eq!(name.as_deref(), Some("feat/linked (worktree linked)"));
    assert_eq!(selection.base.as_deref(), Some("main"));

    let reopened =
        ReviewWorkspace::open(dir.path(), selection.base.as_deref(), selection.target).unwrap();
    assert_eq!(reopened.session.id, original.session.id);
    assert_eq!(reopened.context.base_ref, original.context.base_ref);
    assert_eq!(
        reopened.context.branch_name,
        "feat/linked (worktree linked)"
    );
    assert_eq!(reopened.context.branch(), "feat/linked");
}

#[test]
fn a_comparison_made_from_a_pull_request_keeps_the_base_commit_the_app_resolved() {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "-b", "main"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "one"]);
    let head = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir.path())
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    git(dir.path(), &["branch", "feat/linked"]);
    // The pull request's fetched base is a commit that is on no local branch.
    git(dir.path(), &["checkout", "-b", "release"]);
    std::fs::write(dir.path().join("lib.rs"), "pub fn v() -> i32 { 2 }\n").unwrap();
    git(dir.path(), &["commit", "-am", "two"]);
    let base = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir.path())
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    git(dir.path(), &["checkout", "feat/linked"]);
    git(
        dir.path(),
        &["update-ref", "refs/glintdiff/pr/origin/7/base", &base],
    );
    git(
        dir.path(),
        &["update-ref", "refs/glintdiff/pr/origin/7/head", &head],
    );
    let pr = ReviewWorkspace::open(
        dir.path(),
        None,
        DiffTarget::Range {
            base: "refs/glintdiff/pr/origin/7/base".into(),
            head: "refs/glintdiff/pr/origin/7/head".into(),
            name: None,
            part: glintdiff_core::review_scope::RangePart::All,
        },
    )
    .unwrap();
    assert_eq!(pr.context.base_oid.as_deref(), Some(base.as_str()));
    assert_ne!(
        pr.git.resolve_commit("main").as_deref(),
        Some(base.as_str()),
        "the base is no local branch"
    );

    let worktree = glintdiff_core::refs::WorktreeInfo {
        id: "linked".into(),
        name: "linked".into(),
        path: Some(dir.path().to_path_buf()),
        is_main: false,
        is_current: false,
        head_branch: Some("feat/linked".into()),
        head_oid: Some(head),
        is_locked: false,
        lock_reason: None,
        is_prunable: false,
        is_missing: false,
        glance: None,
        issue_keys: Vec::new(),
    };
    let comparison =
        glintdiff_core::refs::comparison_target(pr.context.base_oid.as_deref().unwrap(), &worktree)
            .unwrap();
    let bin = env!("CARGO_BIN_EXE_glintdiff");
    let cmd = glintdiff_core::assistant::runner::mcp_server_command(
        Path::new(bin),
        dir.path(),
        None,
        &comparison,
        "mcp",
    );
    let parsed = <SharedReview as clap::Parser>::try_parse_from(&cmd[..cmd.len() - 1]).unwrap();
    let selection = parsed.review.selection().unwrap();
    let reopened =
        ReviewWorkspace::open(dir.path(), selection.base.as_deref(), selection.target).unwrap();
    assert_eq!(reopened.context.base_oid.as_deref(), Some(base.as_str()));
    assert_eq!(
        reopened.context.branch_name,
        "feat/linked (worktree linked)"
    );
}

#[test]
fn update_sign_and_verify_manifest_subcommands_round_trip_and_reject_tampering() {
    let dir = tempfile::tempdir().unwrap();
    let assets_dir = dir.path().join("release-assets");
    std::fs::create_dir_all(&assets_dir).unwrap();
    std::fs::write(
        assets_dir.join("glintdiff-gui-v0.2.0-aarch64-apple-darwin.zip"),
        b"mac-gui-archive-bytes",
    )
    .unwrap();
    std::fs::write(
        assets_dir.join("glintdiff-gui-v0.2.0-x86_64-unknown-linux-gnu.tar.zst"),
        b"linux-zst-bytes",
    )
    .unwrap();
    std::fs::write(
        assets_dir.join("glintdiff-v0.2.0-x86_64-unknown-linux-gnu.tar.gz"),
        b"linux-cli-bytes",
    )
    .unwrap();

    let manifest_path = assets_dir.join("latest.json");
    let pub_path = dir.path().join("pubkeys.txt");
    let bin = env!("CARGO_BIN_EXE_glintdiff");

    // 1. Dry-run ephemeral signing works without GLINTDIFF_UPDATE_SIGNING_KEY.
    let sign_out = std::process::Command::new(bin)
        .env_remove("GLINTDIFF_UPDATE_SIGNING_KEY")
        .args([
            "update",
            "sign-manifest",
            "--assets-dir",
            assets_dir.to_str().unwrap(),
            "--tag",
            "v0.2.0",
            "--version",
            "0.2.0",
            "--channel",
            "stable",
            "--sequence",
            "42",
            "--base-url",
            "https://github.com/niklasfp/glintdiff/releases/download/v0.2.0",
            "--notes-url",
            "https://github.com/niklasfp/glintdiff/releases/tag/v0.2.0",
            "--output",
            manifest_path.to_str().unwrap(),
            "--write-public-key",
            pub_path.to_str().unwrap(),
            "--ephemeral-dry-run",
        ])
        .output()
        .unwrap();
    assert!(
        sign_out.status.success(),
        "sign-manifest failed: {}",
        String::from_utf8_lossy(&sign_out.stderr)
    );

    // 2. Verify-manifest succeeds against generated public key and local asset files.
    let verify_out = std::process::Command::new(bin)
        .args([
            "update",
            "verify-manifest",
            "--manifest",
            manifest_path.to_str().unwrap(),
            "--assets-dir",
            assets_dir.to_str().unwrap(),
            "--public-keys-file",
            pub_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        verify_out.status.success(),
        "verify-manifest failed: {}",
        String::from_utf8_lossy(&verify_out.stderr)
    );

    // 3. Tampering with an archive on disk causes verify-manifest to fail.
    std::fs::write(
        assets_dir.join("glintdiff-v0.2.0-x86_64-unknown-linux-gnu.tar.gz"),
        b"tampered-cli-bytes!",
    )
    .unwrap();
    let tampered = std::process::Command::new(bin)
        .args([
            "update",
            "verify-manifest",
            "--manifest",
            manifest_path.to_str().unwrap(),
            "--assets-dir",
            assets_dir.to_str().unwrap(),
            "--public-keys-file",
            pub_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !tampered.status.success(),
        "verify-manifest must reject tampered archive"
    );

    // 4. `glintdiff update` opens no review, so it refuses the switches that choose one.
    for switch in [
        ["--view", "repo"],
        ["--repo", "."],
        ["--base", "main"],
        ["--mode", "committed"],
    ] {
        let refused = std::process::Command::new(bin)
            .args(switch)
            .arg("update")
            .output()
            .unwrap();
        assert_eq!(refused.status.code(), Some(2), "{switch:?}");
        let said = String::from_utf8_lossy(&refused.stderr);
        assert!(said.contains("it opens no review"), "{said}");
    }
}

/// The release workflow asks every shipped binary whether it embeds the keys it was built with.
#[test]
fn update_check_keys_reports_whether_the_build_embeds_the_expected_keys() {
    let bin = env!("CARGO_BIN_EXE_glintdiff");
    // A throwaway key no build embeds: 32 bytes of 0x01, base64.
    let stranger = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
    let ask = |expect: &str| {
        std::process::Command::new(bin)
            .args(["update", "check-keys", "--expect", expect])
            .output()
            .unwrap()
    };

    let refused = ask(stranger);
    assert!(!refused.status.success());
    let said = String::from_utf8_lossy(&refused.stderr);
    match option_env!("GLINTDIFF_UPDATE_PUBLIC_KEYS").filter(|k| !k.trim().is_empty()) {
        // This build has keys: they pass, and the stranger is named as missing.
        Some(keys) => {
            assert!(said.contains(stranger), "{said}");
            let passed = ask(keys);
            assert!(
                passed.status.success(),
                "{}",
                String::from_utf8_lossy(&passed.stderr)
            );
        }
        // A build made without the variable embeds nothing, which is what the check is for.
        None => assert!(
            said.contains("No release signing public keys are embedded"),
            "{said}"
        ),
    }

    let malformed = ask("not-a-key");
    assert!(!malformed.status.success());
}

/// `alice/fix` is a branch of a fork here, and at the host of `origin` it can be a branch with
/// somebody else's pull request: the command line and the MCP server ask for none, and leave
/// out one an earlier version stored.
#[test]
fn a_compared_remote_branch_has_no_pull_request_on_the_command_line_and_over_mcp() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "init"]);
    let origin = "https://github.com/acme/app.git";
    git(repo, &["remote", "add", "origin", origin]);
    git(repo, &["checkout", "-b", "work"]);
    std::fs::write(repo.join("a.txt"), "two\n").unwrap();
    git(repo, &["commit", "-am", "fix"]);
    git(repo, &["update-ref", "refs/remotes/alice/fix", "work"]);
    git(repo, &["checkout", "main"]);

    let host = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    host.set_nonblocking(true).unwrap();
    let config = repo.join("glintdiff.toml");
    let server = format!("http://{}/mcp", host.local_addr().unwrap());
    let text = format!(
        "[github]\nbackend = \"mcp\"\nmcp_server = \"github\"\n\n\
         [mcp_servers.github]\ntransport = \"streamable_http\"\nurl = \"{server}\"\n"
    );
    std::fs::write(&config, text).unwrap();

    let name = "alice/fix (ref refs/remotes/alice/fix)";
    let target = DiffTarget::Range {
        base: "main".into(),
        head: "refs/remotes/alice/fix".into(),
        name: Some(name.into()),
        part: glintdiff_core::review_scope::RangePart::All,
    };
    let ws = ReviewWorkspace::open(repo, None, target).unwrap();
    let somebody_elses = PullRequestInfo {
        provider: "github".into(),
        number: 7,
        url: "https://github.com/acme/app/pull/7".into(),
        title: "Of somebody else".into(),
        ..Default::default()
    };
    ws.store
        .upsert_pr_cache(ws.session.id, &somebody_elses)
        .unwrap();

    let bin = env!("CARGO_BIN_EXE_glintdiff");
    let review = [
        "--repo",
        repo.to_str().unwrap(),
        "--base",
        "main",
        "--head",
        "refs/remotes/alice/fix",
        "--review-name",
        name,
    ];
    let run = |args: &[&str]| {
        let out = Command::new(bin)
            .args(review)
            .args(args)
            .env("GLINTDIFF_CONFIG", &config)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{stderr}");
        (String::from_utf8_lossy(&out.stdout).into_owned(), stderr)
    };
    let (said, warned) = run(&["sync"]);
    assert!(
        said.contains("PR: not looked up for branch `alice/fix`"),
        "{said}"
    );
    let why = "this review is of the remote branch `alice/fix`";
    assert!(warned.contains(why), "{warned}");
    for args in [&["summary", "--json"][..], &["export", "--format", "json"]] {
        let (said, _) = run(args);
        assert!(!said.contains("Of somebody else"), "{args:?}: {said}");
    }

    let mut args: Vec<String> = review.iter().map(ToString::to_string).collect();
    args.push("mcp".into());
    let server = McpServerConfig::Stdio {
        command: bin.to_string(),
        args,
        env: BTreeMap::new(),
    };
    let mut client = McpClient::connect(&server, repo).unwrap();
    let answer = client
        .call_tool("get_pr_and_issue_context", serde_json::json!({}))
        .unwrap()
        .parse_json_value()
        .unwrap();
    assert_eq!(answer["pull_request"], serde_json::Value::Null, "{answer}");
    assert!(answer["note"].as_str().unwrap().contains(why), "{answer}");
    assert!(host.accept().is_err(), "the host was asked");
}

/// Asks `glintdiff mcp` one question after another; `between` runs before each but the first.
fn ask_mcp(repo: &Path, config: &Path, between: &[&dyn Fn()]) -> (Vec<String>, String) {
    use std::io::{BufRead, BufReader, Read, Write};

    let home = tempfile::tempdir().unwrap();
    let mut server = Command::new(env!("CARGO_BIN_EXE_glintdiff"))
        .args(["--repo", repo.to_str().unwrap(), "mcp"])
        .env("HOME", home.path())
        .env("GLINTDIFF_CONFIG", config)
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut stdout = BufReader::new(server.stdout.take().unwrap());
    let call = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_pr_and_issue_context","arguments":{}}}"#;
    let mut answers = Vec::new();
    for at in 0..=between.len() {
        if at > 0 {
            between[at - 1]();
        }
        writeln!(stdin, "{call}").unwrap();
        let mut answer = String::new();
        stdout.read_line(&mut answer).unwrap();
        answers.push(answer);
    }
    drop(stdin);
    let mut stderr = String::new();
    server
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    server.wait().unwrap();
    (answers, stderr)
}

#[test]
fn a_pattern_for_all_repositories_leaves_the_keys_of_other_trackers_recognised() {
    let settings = tempfile::tempdir().unwrap();
    let file = settings.path().join("config.toml");
    let run = |dir: &Path, args: &[&str]| run_with_config(dir, &file, args);
    let dir = issue_branch();
    let repo = dir.path();
    git(repo, &["checkout", "-b", "fix/PROJ-1234-login"]);
    let (_, before, _) = run(repo, &["issue"]);
    assert!(before.contains("PROJ-1234"), "{before}");

    let ticket = "https://t.example.com/<num>";
    run(
        repo,
        &["autolink", "add", "TICKET-", ticket, "--all-repositories"],
    );
    let (_, after, _) = run(repo, &["issue"]);
    assert_eq!(after, before, "an unrelated pattern changes nothing here");

    // One made for this repository says which prefixes are real here.
    run(repo, &["autolink", "add", "TICKET-", ticket]);
    let (_, own, _) = run(repo, &["issue"]);
    assert!(!own.contains("PROJ-1234"), "{own}");
}

#[test]
fn commands_say_on_stderr_that_the_settings_could_not_be_read() {
    let settings = tempfile::tempdir().unwrap();
    let file = settings.path().join("config.toml");
    std::fs::write(&file, "[issue_links]\nfrom_host = false\n[[[\n").unwrap();
    let dir = issue_branch();
    let repo = dir.path();
    // Without a remote the sync has nobody to ask.
    git(repo, &["remote", "remove", "origin"]);
    let said = "settings could not be read";
    for args in [
        &["sync"][..],
        &["sync", "--json"],
        &["issue"],
        &["issue", "show", "--json"],
        &["summary"],
        &["summary", "--json"],
        &["export", "--format", "json"],
    ] {
        let (ok, out, err) = run_with_config(repo, &file, args);
        assert!(ok, "{args:?}: {err}");
        assert_eq!(err.matches(said).count(), 1, "{args:?}: {err}");
        assert!(!out.contains(said), "{args:?}: {out}");
        if args.contains(&"--json") || args.contains(&"json") {
            serde_json::from_str::<serde_json::Value>(&out).expect("stdout is JSON");
        }
    }
    let (answers, err) = ask_mcp(repo, &file, &[&|| {}]);
    assert!(answers.iter().all(|a| a.contains("UTF-8")), "{answers:?}");
    assert_eq!(err.matches(said).count(), 1, "{err}");
}

#[test]
fn the_mcp_server_reads_the_patterns_for_all_repositories_at_each_call() {
    let settings = tempfile::tempdir().unwrap();
    let file = settings.path().join("config.toml");
    let dir = issue_branch();
    let link = "https://jira.example.com/browse/PROJ-1234";
    let add = || {
        let args = [
            "autolink",
            "add",
            "PROJ-",
            PROJ_TEMPLATE,
            "--all-repositories",
        ];
        assert!(run_with_config(dir.path(), &file, &args).0);
    };
    // A file that is being edited and does not parse leaves what was read last in use.
    let breaks = || std::fs::write(&file, "[[[").unwrap();
    let (answers, err) = ask_mcp(dir.path(), &file, &[&add, &breaks]);
    assert!(!answers[0].contains(link), "{}", answers[0]);
    assert!(answers[1].contains(link), "{}", answers[1]);
    assert!(answers[2].contains(link), "{}", answers[2]);
    assert_eq!(
        err.matches("settings could not be read").count(),
        1,
        "{err}"
    );
}

#[test]
fn a_list_as_json_imports_as_the_same_patterns() {
    let settings = tempfile::tempdir().unwrap();
    let file = settings.path().join("config.toml");
    let run = |dir: &Path, args: &[&str]| run_with_config(dir, &file, args);
    let (first, second) = (issue_branch(), issue_branch());
    let own = "https://own.example.com/<num>";
    run(first.path(), &["autolink", "add", "PROJ-", own]);
    for prefix in ["PROJ-", "TICKET-"] {
        let args = [
            "autolink",
            "add",
            prefix,
            PROJ_TEMPLATE,
            "--all-repositories",
        ];
        run(first.path(), &args);
    }
    let saved = settings.path().join("list.json");
    let list = |dir: &Path, args: &[&str]| {
        let (ok, out, err) = run(dir, &[&["autolink", "list", "--json"], args].concat());
        assert!(ok, "{err}");
        serde_json::from_str::<serde_json::Value>(&out).unwrap()
    };
    let import = |dir: &Path, args: &[&str]| {
        let file = saved.to_str().unwrap();
        let (ok, out, err) = run(dir, &[&["autolink", "import", file], args].concat());
        assert!(ok, "{err}");
        out
    };

    let listed = list(first.path(), &[]);
    assert_eq!(listed.as_array().unwrap().len(), 3);
    std::fs::write(&saved, listed.to_string()).unwrap();
    let out = import(second.path(), &["--replace"]);
    assert!(out.contains("Imported 1 autolinks"), "{out}");
    assert!(
        out.contains("Left out 2 patterns that are not of the repository"),
        "{out}"
    );
    assert_eq!(list(second.path(), &[]), listed);

    // The list of the patterns for all repositories goes back there.
    let everywhere = list(second.path(), &["--all-repositories"]);
    std::fs::write(&saved, everywhere.to_string()).unwrap();
    run(
        first.path(),
        &["autolink", "remove", "TICKET-", "--all-repositories"],
    );
    import(first.path(), &["--all-repositories"]);
    assert_eq!(list(first.path(), &["--all-repositories"]), everywhere);
}
