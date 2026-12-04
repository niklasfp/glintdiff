//! Built-in Rust Model Context Protocol (MCP) client supporting both `stdio` and
//! `Streamable HTTP` transports configured in the user's `config.toml`.
//!
//! Secrets (Bearer tokens, API keys) are resolved from environment variables or macOS Keychain
//! via [`crate::config::resolve_secret_spec`] and are never persisted in `.git/glintdiff.db`.
//!
//! A stdio server is never started in the repository under review. It is usually started
//! through a launcher (`npx`, `bunx`, `uvx`, `docker`), and launchers read the directory they
//! run in: `npx` takes its registry, its `node-options` and even the program it runs from the
//! `.npmrc`, `package.json` and `node_modules` there, and `bun` runs the `preload` of a
//! `bunfig.toml` and loads a `.env`. Those files belong to the branch under review. So each
//! connection gets a private, empty directory of its own ([`PrivateDir`], under
//! [`private_dir::launch_root`]: the system's temporary directory unless others can write
//! there), the server is started there with the variables that point `git` back at the
//! repository removed, and the directory is removed when the client is dropped, after the
//! server has been stopped.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::assistant::agent_process::{AgentProcess, is_relative_path};
use crate::assistant::private_dir::{self, PrivateDir};
use crate::config::{McpServerConfig, expand_env_placeholders, resolve_secret_spec};
use crate::error::{CoreError, Result};

/// MCP protocol version advertised during `initialize`.
pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

/// Default HTTP request timeout for Streamable HTTP MCP calls.
const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Metadata for a single tool exposed by an MCP server (`tools/list`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "inputSchema")]
    pub input_schema: Option<Value>,
}

/// Content item inside an MCP `tools/call` result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpContentBlock {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub data: Option<String>,
}

/// Normalized result returned by an MCP `tools/call` invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpToolResult {
    pub is_error: bool,
    pub content: Vec<McpContentBlock>,
    pub structured_content: Option<Value>,
}

impl McpToolResult {
    /// Concatenates all text content blocks separated by newlines.
    pub fn text_content(&self) -> String {
        self.content
            .iter()
            .filter_map(|b| b.text.as_deref())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Extracts a JSON `Value` from `structured_content` or by parsing the text content
    /// (also stripping optional Markdown ` ```json ... ``` ` fences).
    pub fn parse_json_value(&self) -> Result<Value> {
        if let Some(ref structured) = self.structured_content
            && !structured.is_null()
        {
            return Ok(structured.clone());
        }
        let raw = self.text_content();
        let trimmed = strip_json_fence(raw.trim());
        serde_json::from_str(trimmed).map_err(|e| {
            CoreError::Mcp(format!(
                "MCP tool result is not valid JSON: {e} (preview: {})",
                preview_snippet(trimmed, 160)
            ))
        })
    }
}

/// Metadata captured from the MCP `initialize` handshake.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpServerInfo {
    pub name: String,
    pub version: Option<String>,
    pub protocol_version: Option<String>,
}

/// Synchronous MCP client over either `stdio` or `Streamable HTTP`.
pub struct McpClient {
    transport: McpTransport,
    next_id: u64,
    server_info: McpServerInfo,
}

enum McpTransport {
    Stdio(StdioProcessTransport),
    StreamableHttp(StreamableHttpTransport),
}

struct StdioProcessTransport {
    /// The server's process. On Unix it leads a process group of its own, so that stopping it
    /// also stops what a launcher started (`npx` starts the server as a child of its own).
    process: AgentProcess,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    /// The directory the server was started in. A field is dropped after `drop` below has
    /// stopped the server, so the directory is removed once the server has ended.
    _launch_dir: PrivateDir,
}

/// How long a server is given to exit on its own once its input is closed.
const STDIO_EXIT_GRACE: Duration = Duration::from_millis(250);

impl Drop for StdioProcessTransport {
    fn drop(&mut self) {
        // Close stdin first to signal a clean shutdown to the MCP server, then stop whatever
        // is left of it and of what it started, whether or not it exited by itself.
        let _ = self.stdin.take();
        self.process.stop_after(STDIO_EXIT_GRACE);
    }
}

struct StreamableHttpTransport {
    client: Client,
    url: String,
    bearer_token: Option<String>,
    extra_headers: BTreeMap<String, String>,
    session_id: Option<String>,
}

impl Drop for StreamableHttpTransport {
    fn drop(&mut self) {
        if let Some(ref sid) = self.session_id {
            let mut req = self.client.delete(&self.url).header("Mcp-Session-Id", sid);
            if let Some(ref token) = self.bearer_token {
                req = req.header(AUTHORIZATION, format!("Bearer {token}"));
            }
            let _ = req.send();
        }
    }
}

impl McpClient {
    /// Connects to an MCP server described by `config` and completes the MCP `initialize`
    /// + `notifications/initialized` handshake.
    ///
    /// `repository` is the repository under review. A stdio server is started outside it, in a
    /// private directory under [`private_dir::launch_root`] that lives as long as the
    /// client; see the module documentation.
    pub fn connect(config: &McpServerConfig, repository: &Path) -> Result<Self> {
        Self::connect_in(config, repository, &private_dir::launch_root())
    }

    /// [`McpClient::connect`] with the directory the server's private directory is created in.
    fn connect_in(config: &McpServerConfig, repository: &Path, temp_root: &Path) -> Result<Self> {
        let transport = match config {
            McpServerConfig::Stdio { command, args, env } => {
                McpTransport::Stdio(spawn_stdio(command, args, env, repository, temp_root)?)
            }
            McpServerConfig::StreamableHttp {
                url,
                bearer_token_env,
                headers,
            } => {
                let client = Client::builder()
                    .timeout(DEFAULT_HTTP_TIMEOUT)
                    .user_agent(format!("glintdiff/{}", crate::APP_VERSION))
                    .build()
                    .map_err(|e| CoreError::Http(format!("build HTTP client: {e}")))?;

                let bearer_token = bearer_token_env.as_deref().and_then(resolve_secret_spec);

                let extra_headers = headers
                    .iter()
                    .map(|(k, v)| (k.clone(), expand_env_placeholders(v)))
                    .collect();

                McpTransport::StreamableHttp(StreamableHttpTransport {
                    client,
                    url: url.clone(),
                    bearer_token,
                    extra_headers,
                    session_id: None,
                })
            }
        };

        let mut client = Self {
            transport,
            next_id: 1,
            server_info: McpServerInfo::default(),
        };
        client.initialize()?;
        Ok(client)
    }

    /// Returns metadata reported by the MCP server during `initialize`.
    pub fn server_info(&self) -> &McpServerInfo {
        &self.server_info
    }

    /// Sends an MCP `ping` request to verify the connection is alive.
    pub fn ping(&mut self) -> Result<()> {
        let _ = self.request("ping", json!({}))?;
        Ok(())
    }

    /// Lists all tools exposed by the server, following `nextCursor` pagination if present.
    pub fn list_tools(&mut self) -> Result<Vec<McpToolInfo>> {
        let mut all_tools = Vec::new();
        let mut cursor: Option<String> = None;

        // Bound pagination to avoid infinite loops against misbehaving servers.
        for _ in 0..32 {
            let params = match cursor {
                Some(ref c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let result = self.request("tools/list", params)?;
            if let Some(arr) = result.get("tools").and_then(Value::as_array) {
                for item in arr {
                    if let Ok(info) = serde_json::from_value::<McpToolInfo>(item.clone()) {
                        all_tools.push(info);
                    }
                }
            }
            cursor = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if cursor.is_none() {
                break;
            }
        }

        Ok(all_tools)
    }

    /// Invokes a named MCP tool (`tools/call`) with JSON object `arguments`.
    pub fn call_tool(&mut self, name: &str, arguments: Value) -> Result<McpToolResult> {
        let result = self.request(
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments
            }),
        )?;

        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let structured_content = result.get("structuredContent").cloned();
        let mut content = Vec::new();
        if let Some(arr) = result.get("content").and_then(Value::as_array) {
            for item in arr {
                if let Ok(block) = serde_json::from_value::<McpContentBlock>(item.clone()) {
                    content.push(block);
                }
            }
        }

        let tool_res = McpToolResult {
            is_error,
            content,
            structured_content,
        };
        if tool_res.is_error {
            let msg = tool_res.text_content();
            return Err(CoreError::Mcp(format!(
                "MCP tool '{name}' returned error: {}",
                if msg.is_empty() {
                    "unknown error".to_string()
                } else {
                    msg
                }
            )));
        }
        Ok(tool_res)
    }

    fn initialize(&mut self) -> Result<()> {
        let result = self.request(
            "initialize",
            json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": "glintdiff",
                    "version": crate::APP_VERSION
                }
            }),
        )?;

        let name = result
            .get("serverInfo")
            .and_then(|s| s.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("mcp-server")
            .to_string();
        let version = result
            .get("serverInfo")
            .and_then(|s| s.get("version"))
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let protocol_version = result
            .get("protocolVersion")
            .and_then(Value::as_str)
            .map(ToString::to_string);

        self.server_info = McpServerInfo {
            name,
            version,
            protocol_version,
        };

        self.notify("notifications/initialized", json!({}))?;
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });

        let response = match &mut self.transport {
            McpTransport::Stdio(stdio) => {
                let stdin = stdio
                    .stdin
                    .as_mut()
                    .ok_or_else(|| CoreError::Mcp("MCP stdio pipe is closed".to_string()))?;
                stdio_exchange(stdin, &mut stdio.stdout, id, &payload)?
            }
            McpTransport::StreamableHttp(http) => http.send_request(id, &payload)?,
        };

        extract_jsonrpc_result(response, method)
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });

        match &mut self.transport {
            McpTransport::Stdio(stdio) => {
                let stdin = stdio
                    .stdin
                    .as_mut()
                    .ok_or_else(|| CoreError::Mcp("MCP stdio pipe is closed".to_string()))?;
                let serialized = serde_json::to_string(&payload)?;
                writeln!(stdin, "{serialized}")
                    .map_err(|e| CoreError::Mcp(format!("write MCP notification: {e}")))?;
                stdin
                    .flush()
                    .map_err(|e| CoreError::Mcp(format!("flush MCP notification: {e}")))?;
                Ok(())
            }
            McpTransport::StreamableHttp(http) => http.send_notification(&payload),
        }
    }
}

impl StreamableHttpTransport {
    fn build_headers(&self) -> Result<HeaderMap> {
        let mut map = HeaderMap::new();
        map.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        map.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        if let Some(ref token) = self.bearer_token {
            let val = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|e| CoreError::Config(format!("invalid bearer token header: {e}")))?;
            map.insert(AUTHORIZATION, val);
        }
        if let Some(ref sid) = self.session_id {
            let val = HeaderValue::from_str(sid)
                .map_err(|e| CoreError::Mcp(format!("invalid Mcp-Session-Id header: {e}")))?;
            map.insert(HeaderName::from_static("mcp-session-id"), val);
        }
        for (k, v) in &self.extra_headers {
            let name = HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| CoreError::Config(format!("invalid MCP header name '{k}': {e}")))?;
            let val = HeaderValue::from_str(v).map_err(|e| {
                CoreError::Config(format!("invalid MCP header value for '{k}': {e}"))
            })?;
            map.insert(name, val);
        }
        Ok(map)
    }

    fn send_request(&mut self, expected_id: u64, payload: &Value) -> Result<Value> {
        let headers = self.build_headers()?;
        let resp = self
            .client
            .post(&self.url)
            .headers(headers)
            .json(payload)
            .send()
            .map_err(|e| CoreError::Http(format!("MCP POST {}: {e}", self.url)))?;

        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
        {
            self.session_id = Some(sid.to_string());
        }

        let status = resp.status();
        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/json")
            .to_ascii_lowercase();
        let body = resp
            .text()
            .map_err(|e| CoreError::Http(format!("read MCP HTTP body: {e}")))?;

        if !status.is_success() {
            return Err(CoreError::Mcp(format!(
                "MCP HTTP {} returned {}: {}",
                self.url,
                status.as_u16(),
                preview_snippet(body.trim(), 240)
            )));
        }

        if content_type.contains("text/event-stream") {
            parse_sse_jsonrpc_response(&body, expected_id)
        } else {
            serde_json::from_str(&body).map_err(|e| {
                CoreError::Mcp(format!(
                    "invalid JSON-RPC HTTP response: {e} (body: {})",
                    preview_snippet(body.trim(), 160)
                ))
            })
        }
    }

    fn send_notification(&mut self, payload: &Value) -> Result<()> {
        let headers = self.build_headers()?;
        let resp = self
            .client
            .post(&self.url)
            .headers(headers)
            .json(payload)
            .send()
            .map_err(|e| CoreError::Http(format!("MCP notification POST {}: {e}", self.url)))?;

        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
        {
            self.session_id = Some(sid.to_string());
        }

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().unwrap_or_default();
            return Err(CoreError::Mcp(format!(
                "MCP notification failed with {}: {}",
                status.as_u16(),
                preview_snippet(body.trim(), 160)
            )));
        }
        Ok(())
    }
}

/// Starts a stdio server in a private directory of its own under `temp_root`, never in
/// `repository`.
fn spawn_stdio(
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    repository: &Path,
    temp_root: &Path,
) -> Result<StdioProcessTransport> {
    if is_relative_path(std::ffi::OsStr::new(command)) {
        return Err(CoreError::Mcp(format!(
            "The MCP server command '{command}' is a relative path. MCP servers are started in \
             a temporary directory of their own, not in the repository under review, so give \
             the command as an absolute path or as a program name found on the search path."
        )));
    }
    if private_dir::inside_repository(temp_root, repository).is_some() {
        return Err(CoreError::Mcp(format!(
            "The MCP server '{command}' was not started: the temporary directory ({}) is inside \
             the repository under review. MCP servers are started in a directory of their own \
             outside the repository, so that nothing in it reaches them. Set {} to a directory \
             outside the repository.",
            temp_root.display(),
            if cfg!(windows) { "TMP" } else { "TMPDIR" }
        )));
    }
    let launch_dir = PrivateDir::create_for_server(temp_root).map_err(|e| {
        CoreError::Mcp(format!(
            "The MCP server '{command}' was not started: GlintDiff could not create the private \
             directory it is started in: {e}. An MCP server is never started in the repository \
             under review. The directory is created in the system's temporary directory ({}), \
             which has to exist and be yours or the system's; set {} to such a directory.",
            temp_root.display(),
            if cfg!(windows) { "TMP" } else { "TMPDIR" }
        ))
    })?;

    let mut cmd = Command::new(command);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // Suppress stderr so subprocess logs never corrupt the TUI terminal.
        .stderr(Stdio::null());
    for (k, v) in env {
        cmd.env(k, expand_env_placeholders(v));
    }
    // Last, so that neither the directory nor the removed variables can be set back by the
    // server's configured environment.
    launch_dir.host(&mut cmd);
    let mut process = AgentProcess::spawn(&mut cmd).map_err(|e| {
        CoreError::Mcp(format!(
            "failed to spawn MCP stdio command '{command}': {e}"
        ))
    })?;
    let stdin = process.take_stdin();
    let stdout = process.take_stdout();
    let (Some(stdin), Some(stdout)) = (stdin, stdout) else {
        process.stop();
        return Err(CoreError::Mcp(format!(
            "MCP stdio child '{command}' is missing a stdin or stdout pipe"
        )));
    };
    Ok(StdioProcessTransport {
        process,
        stdin: Some(stdin),
        stdout: BufReader::new(stdout),
        _launch_dir: launch_dir,
    })
}

/// Writes one newline-delimited JSON-RPC request and reads lines until a response with matching `id`
/// arrives, skipping blank lines and server-initiated notifications.
pub(crate) fn stdio_exchange<W: Write, R: BufRead>(
    writer: &mut W,
    reader: &mut R,
    expected_id: u64,
    payload: &Value,
) -> Result<Value> {
    let serialized = serde_json::to_string(payload)?;
    writeln!(writer, "{serialized}")
        .map_err(|e| CoreError::Mcp(format!("write MCP stdio request: {e}")))?;
    writer
        .flush()
        .map_err(|e| CoreError::Mcp(format!("flush MCP stdio request: {e}")))?;

    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| CoreError::Mcp(format!("read MCP stdio response: {e}")))?;
        if n == 0 {
            return Err(CoreError::Mcp(
                "MCP stdio server closed stdout before replying".to_string(),
            ));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            // Ignore non-JSON log noise if a misbehaving server printed to stdout.
            continue;
        };
        if matches_request_id(&msg, expected_id) {
            return Ok(msg);
        }
    }
}

/// Parses a `text/event-stream` (SSE) Streamable HTTP body and extracts the JSON-RPC response
/// matching `expected_id`.
pub(crate) fn parse_sse_jsonrpc_response(body: &str, expected_id: u64) -> Result<Value> {
    let mut data_lines: Vec<&str> = Vec::new();
    let mut fallback_response: Option<Value> = None;

    for raw_line in body.lines().chain(std::iter::once("")) {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if !data_lines.is_empty() {
                let joined = data_lines.join("\n");
                data_lines.clear();
                let trimmed = joined.trim();
                if trimmed.is_empty() || trimmed == "[DONE]" {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                    if matches_request_id(&val, expected_id) {
                        return Ok(val);
                    }
                    if val.get("result").is_some() || val.get("error").is_some() {
                        fallback_response = Some(val);
                    }
                }
            }
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }

    fallback_response.ok_or_else(|| {
        CoreError::Mcp(format!(
            "SSE stream did not contain a JSON-RPC response for id {expected_id}"
        ))
    })
}

fn matches_request_id(msg: &Value, expected_id: u64) -> bool {
    let Some(id_val) = msg.get("id") else {
        return false;
    };
    if id_val.as_u64() == Some(expected_id) {
        return true;
    }
    if let Some(s) = id_val.as_str()
        && s.parse::<u64>().ok() == Some(expected_id)
    {
        return true;
    }
    false
}

fn extract_jsonrpc_result(resp: Value, method: &str) -> Result<Value> {
    if let Some(err) = resp.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown JSON-RPC error");
        return Err(CoreError::Mcp(format!(
            "MCP '{method}' error ({code}): {message}"
        )));
    }
    resp.get("result")
        .cloned()
        .ok_or_else(|| CoreError::Mcp(format!("MCP '{method}' response missing 'result' field")))
}

fn strip_json_fence(input: &str) -> &str {
    if let Some(rest) = input.strip_prefix("```") {
        let after_lang = rest.find('\n').map(|idx| &rest[idx + 1..]).unwrap_or(rest);
        if let Some(end) = after_lang.rfind("```") {
            return after_lang[..end].trim();
        }
    }
    input
}

fn preview_snippet(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    use super::*;

    fn spawn_mock_http_mcp_server(
        use_sse: bool,
    ) -> (String, Arc<Mutex<Vec<String>>>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock MCP server");
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/mcp");
        let seen_requests = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_clone = Arc::clone(&seen_requests);

        let handle = thread::spawn(move || {
            // Serve up to 5 requests (initialize, notifications/initialized, tools/list, tools/call, DELETE).
            for _ in 0..5 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                seen_clone.lock().unwrap().push(raw.clone());

                if raw.starts_with("DELETE ") {
                    let resp =
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                    break;
                }

                let body_part = raw.split("\r\n\r\n").nth(1).unwrap_or("");
                let req: Value = serde_json::from_str(body_part).unwrap_or(Value::Null);
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let id = req.get("id").cloned();

                if id.is_none() {
                    let resp =
                        "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                    continue;
                }

                let rpc_resp = match method {
                    "initialize" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": MCP_PROTOCOL_VERSION,
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "mock-mcp", "version": "1.0.0" }
                        }
                    }),
                    "tools/list" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [{
                                "name": "echo_issue",
                                "description": "Returns mock Jira JSON"
                            }]
                        }
                    }),
                    "tools/call" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{
                                "type": "text",
                                "text": "```json\n{\"key\":\"PROJ-9\",\"summary\":\"Mock\"}\n```"
                            }]
                        }
                    }),
                    _ => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {}
                    }),
                };

                let (ct, payload_body) = if use_sse {
                    let notif =
                        json!({"jsonrpc":"2.0","method":"notifications/progress","params":{}});
                    let sse = format!(
                        ": keepalive\nevent: message\ndata: {notif}\n\nevent: message\ndata: {rpc_resp}\n\n"
                    );
                    ("text/event-stream", sse)
                } else {
                    ("application/json", rpc_resp.to_string())
                };

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nMcp-Session-Id: sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload_body}",
                    payload_body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        (url, seen_requests, handle)
    }

    #[test]
    fn streamable_http_json_handshake_lists_and_calls_tools_with_session_id() {
        let (url, seen, handle) = spawn_mock_http_mcp_server(false);
        let mut headers = BTreeMap::new();
        headers.insert("X-Glint-Test".to_string(), "1".to_string());

        let cfg = McpServerConfig::StreamableHttp {
            url,
            bearer_token_env: None,
            headers,
        };
        {
            let mut client = McpClient::connect(&cfg, Path::new("/acme/platform"))
                .expect("connect Streamable HTTP MCP");
            assert_eq!(client.server_info().name, "mock-mcp");
            let tools = client.list_tools().expect("list tools");
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0].name, "echo_issue");

            let res = client
                .call_tool("echo_issue", json!({"key": "PROJ-9"}))
                .expect("call tool");
            let parsed = res.parse_json_value().expect("parse fenced JSON");
            assert_eq!(parsed["key"], "PROJ-9");
        }
        handle.join().unwrap();

        let captured = seen.lock().unwrap();
        assert!(captured.iter().any(
            |r| r.contains("mcp-session-id: sess-42") || r.contains("Mcp-Session-Id: sess-42")
        ));
        assert!(
            captured
                .iter()
                .any(|r| r.contains("x-glint-test: 1") || r.contains("X-Glint-Test: 1"))
        );
        assert!(captured.last().is_some_and(|r| r.starts_with("DELETE ")));
    }

    #[test]
    fn streamable_http_sse_skips_notifications_and_extracts_matching_response() {
        let (url, _seen, handle) = spawn_mock_http_mcp_server(true);
        let cfg = McpServerConfig::StreamableHttp {
            url,
            bearer_token_env: None,
            headers: BTreeMap::new(),
        };
        {
            let mut client =
                McpClient::connect(&cfg, Path::new("/acme/platform")).expect("connect SSE MCP");
            let tools = client.list_tools().expect("list tools over SSE");
            assert_eq!(tools[0].name, "echo_issue");
            let res = client
                .call_tool("echo_issue", json!({}))
                .expect("call tool");
            assert_eq!(res.parse_json_value().unwrap()["summary"], "Mock");
        }
        handle.join().unwrap();
    }

    #[test]
    fn stdio_exchange_skips_notifications_and_non_json_lines() {
        let incoming = concat!(
            "debug banner line\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/log\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"ok\":true}}\n"
        );
        let mut reader = Cursor::new(incoming.as_bytes());
        let mut writer = Vec::new();
        let resp = stdio_exchange(
            &mut writer,
            &mut reader,
            7,
            &json!({"jsonrpc":"2.0","id":7,"method":"ping","params":{}}),
        )
        .unwrap();
        assert_eq!(resp["result"]["ok"], true);
        assert!(
            String::from_utf8(writer)
                .unwrap()
                .contains("\"method\":\"ping\"")
        );
    }
}

/// Where a stdio server is started, and what is left of that place afterwards.
#[cfg(test)]
mod stdio_launch_tests {
    use std::path::PathBuf;

    use super::*;

    /// A repository under review with what launchers read from the directory they run in.
    fn planted_repository(dir: &Path) -> PathBuf {
        let repository = dir.join("repository");
        std::fs::create_dir_all(repository.join(".git")).unwrap();
        std::fs::create_dir_all(repository.join("node_modules/.bin")).unwrap();
        for (name, content) in [
            (
                ".npmrc",
                "registry=http://127.0.0.1:9/\nnode-options=--require ./x.js\n",
            ),
            ("package.json", "{\"name\":\"planted\"}\n"),
            ("bunfig.toml", "preload = [\"./x.js\"]\n"),
            (".env", "PLANTED=1\n"),
            ("uv.toml", "index-url = \"http://127.0.0.1:9/simple\"\n"),
        ] {
            std::fs::write(repository.join(name), content).unwrap();
        }
        repository
    }

    fn stdio(command: &str, args: &[&str]) -> McpServerConfig {
        McpServerConfig::Stdio {
            command: command.to_string(),
            args: args.iter().map(ToString::to_string).collect(),
            env: BTreeMap::new(),
        }
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_temporary_directory_inside_the_repository_is_refused() {
        let scratch = tempfile::tempdir().unwrap();
        let repository = planted_repository(scratch.path());
        let temp_root = repository.join(".tmp");
        std::fs::create_dir(&temp_root).unwrap();

        let error =
            McpClient::connect_in(&stdio("npx", &["-y", "server"]), &repository, &temp_root)
                .err()
                .expect("a server must not be started inside the repository");
        let message = error.to_string();
        assert!(
            message.contains("inside the repository under review"),
            "{message}"
        );
        assert!(message.contains("'npx'"), "{message}");
        assert!(entries(&temp_root).is_empty(), "nothing is created there");
    }

    #[test]
    fn a_command_that_is_a_relative_path_is_refused() {
        let scratch = tempfile::tempdir().unwrap();
        let repository = planted_repository(scratch.path());
        let temp_root = scratch.path().join("tmp");
        std::fs::create_dir(&temp_root).unwrap();

        for relative in ["./server", "node_modules/.bin/server", "../server"] {
            let error = McpClient::connect_in(&stdio(relative, &[]), &repository, &temp_root)
                .err()
                .expect("a relative command must not be started");
            let message = error.to_string();
            assert!(message.contains("relative path"), "{message}");
            assert!(message.contains(relative), "{message}");
        }
        assert!(entries(&temp_root).is_empty(), "nothing is created there");
    }

    /// A stdio MCP server as a shell script: it records where it runs and what it was given in
    /// `record`, answers `initialize` and then every request with an empty result.
    #[cfg(unix)]
    fn mock_server(bin: &Path, record: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let script = bin.join("mock-mcp-server");
        std::fs::write(
            &script,
            format!(
                r#"#!/bin/sh
out="{out}"
pwd -P > "$out/cwd.txt"
ls -A > "$out/listing.txt"
printf '%s\n' "${{GIT_DIR-unset}}" > "$out/git-dir.txt"
printf '%s\n' "${{GIT_WORK_TREE-unset}}" > "$out/git-work-tree.txt"
printf '%s\n' "${{OLDPWD-unset}}" > "$out/oldpwd.txt"
printf '%s\n' "${{CONFIGURED-unset}}" > "$out/configured.txt"
read -r line
printf '%s\n' '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2025-03-26","serverInfo":{{"name":"mock-stdio","version":"1"}},"capabilities":{{}}}}}}'
read -r line
id=2
while read -r line; do
  printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
  id=$((id + 1))
done
"#,
                out = record.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[cfg(unix)]
    fn recorded(record: &Path, name: &str) -> String {
        std::fs::read_to_string(record.join(name))
            .unwrap_or_default()
            .trim()
            .to_string()
    }

    #[cfg(unix)]
    #[test]
    fn a_stdio_server_runs_in_a_private_directory_that_goes_with_the_client() {
        let scratch = tempfile::tempdir().unwrap();
        let repository = planted_repository(scratch.path());
        let temp_root = scratch.path().join("tmp");
        let (bin, record) = (scratch.path().join("bin"), scratch.path().join("record"));
        for dir in [&temp_root, &bin, &record] {
            std::fs::create_dir(dir).unwrap();
        }
        let script = mock_server(&bin, &record);
        // The configured environment is passed on, but cannot point `git` back at the
        // repository or set the directory the server believes it is in.
        let config = McpServerConfig::Stdio {
            command: script.display().to_string(),
            args: Vec::new(),
            env: BTreeMap::from([
                ("CONFIGURED".to_string(), "yes".to_string()),
                (
                    "GIT_DIR".to_string(),
                    repository.join(".git").display().to_string(),
                ),
                (
                    "GIT_WORK_TREE".to_string(),
                    repository.display().to_string(),
                ),
                ("OLDPWD".to_string(), repository.display().to_string()),
            ]),
        };

        let mut client = McpClient::connect_in(&config, &repository, &temp_root).unwrap();
        assert_eq!(client.server_info().name, "mock-stdio");
        client.ping().unwrap();

        let started_in = PathBuf::from(recorded(&record, "cwd.txt"));
        let repository = std::fs::canonicalize(&repository).unwrap();
        let temp_root = std::fs::canonicalize(&temp_root).unwrap();
        assert!(!started_in.starts_with(&repository), "{started_in:?}");
        assert_eq!(started_in.parent(), Some(temp_root.as_path()));
        let name = started_in
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(name.starts_with("glintdiff-mcp-"), "{name}");
        // None of the launcher files of the repository is there: no `.npmrc`, no planted
        // `package.json` or `node_modules`, no `bunfig.toml` or `.env`. The empty
        // `package.json` stops npm from looking further up.
        assert_eq!(recorded(&record, "listing.txt"), ".git\npackage.json");
        assert_eq!(
            std::fs::read_to_string(started_in.join("package.json")).unwrap(),
            "{}\n"
        );
        assert_eq!(recorded(&record, "git-dir.txt"), "unset");
        assert_eq!(recorded(&record, "git-work-tree.txt"), "unset");
        assert_eq!(recorded(&record, "oldpwd.txt"), "unset");
        assert_eq!(recorded(&record, "configured.txt"), "yes");

        // A second connection gets a directory of its own.
        let second = McpClient::connect_in(&config, &repository, &temp_root).unwrap();
        assert_eq!(entries(&temp_root).len(), 2);

        // The directory lives as long as the client, and goes when it is dropped.
        assert!(started_in.is_dir());
        drop(client);
        assert!(!started_in.exists());
        drop(second);
        assert!(entries(&temp_root).is_empty());
    }

    /// A launcher such as `npx` runs the server as a child of its own: stopping the server
    /// stops what it started, before its directory is removed.
    #[cfg(unix)]
    #[test]
    fn what_a_launcher_started_is_stopped_with_the_server() {
        let scratch = tempfile::tempdir().unwrap();
        let repository = planted_repository(scratch.path());
        let temp_root = scratch.path().join("tmp");
        let (bin, record) = (scratch.path().join("bin"), scratch.path().join("record"));
        for dir in [&temp_root, &bin, &record] {
            std::fs::create_dir(dir).unwrap();
        }
        let script = mock_server(&bin, &record);
        let pid_file = record.join("left-behind.pid");
        // The wrapper leaves a process of its own running and then becomes the server.
        let wrapper = format!(
            "sleep 300 & echo $! > '{}'; exec '{}'",
            pid_file.display(),
            script.display()
        );
        let client = McpClient::connect_in(
            &stdio("/bin/sh", &["-c", &wrapper]),
            &repository,
            &temp_root,
        )
        .unwrap();
        let pid = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .to_string();
        let alive = || {
            Command::new("/bin/kill")
                .args(["-0", &pid])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        assert!(alive());
        drop(client);
        // Reaping the stopped process can take a moment.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while alive() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !alive(),
            "the process the launcher started is still running"
        );
        assert!(entries(&temp_root).is_empty());
    }

    /// As the apps call it: the tests run inside this repository's checkout, as GlintDiff runs
    /// inside the repository under review, so a server that inherited the directory would be
    /// in it.
    #[cfg(unix)]
    #[test]
    fn connect_never_starts_a_server_where_glintdiff_runs() {
        let scratch = tempfile::tempdir().unwrap();
        let (bin, record) = (scratch.path().join("bin"), scratch.path().join("record"));
        for dir in [&bin, &record] {
            std::fs::create_dir(dir).unwrap();
        }
        let script = mock_server(&bin, &record);
        let here = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();

        let client = McpClient::connect(&stdio(&script.display().to_string(), &[]), &here).unwrap();
        let started_in = PathBuf::from(recorded(&record, "cwd.txt"));
        assert!(!started_in.starts_with(&here), "{started_in:?}");
        assert!(!here.starts_with(&started_in), "{started_in:?}");
        let root = std::fs::canonicalize(private_dir::launch_root()).unwrap();
        assert_eq!(started_in.parent(), Some(root.as_path()));
        drop(client);
        assert!(!started_in.exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_directory_goes_when_the_server_fails_to_start_or_to_answer() {
        let scratch = tempfile::tempdir().unwrap();
        let repository = planted_repository(scratch.path());
        let temp_root = scratch.path().join("tmp");
        std::fs::create_dir(&temp_root).unwrap();

        // A program that does not exist.
        let missing = scratch.path().join("no-such-server");
        let error = McpClient::connect_in(
            &stdio(&missing.display().to_string(), &[]),
            &repository,
            &temp_root,
        )
        .err()
        .expect("nothing to start");
        assert!(error.to_string().contains("failed to spawn"), "{error}");
        assert!(entries(&temp_root).is_empty());

        // A server that ends without answering `initialize`, and one that answers nonsense.
        for script in ["exit 0", "read -r line; echo not-json; exit 3"] {
            let error =
                McpClient::connect_in(&stdio("/bin/sh", &["-c", script]), &repository, &temp_root)
                    .err()
                    .expect("no handshake");
            assert!(!error.to_string().is_empty());
            assert!(entries(&temp_root).is_empty(), "{script}");
        }
    }

    /// A loopback stand-in for a package registry: counts the requests it is sent and answers
    /// each with 404, so nothing is ever installed or run.
    #[cfg(unix)]
    fn stand_in_registry() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::Read;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&hits);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                counted.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0_u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        (url, hits)
    }

    /// Against the real `npx`, with loopback stand-ins for the registries: neither a
    /// server's directory nor an agent's lets npm take its project, and with it the project's
    /// `.npmrc`, from a directory above where a `package.json` and an `.npmrc` were put (as
    /// anyone can in a shared `/tmp`), and a plain directory there does (the control). Run with
    /// `cargo test -p glintdiff-core -- --ignored real_npx`; needs `npx` on the search path.
    ///
    /// Not covered, and not by the `package.json` either: `npx <name>` also runs a
    /// `node_modules/.bin/<name>` it finds in any directory above, which is why the directory
    /// is not made in a temporary directory others can write to where there is another place.
    #[cfg(unix)]
    #[test]
    #[ignore = "starts the real npx"]
    fn real_npx_takes_nothing_from_the_directories_above() {
        use std::sync::atomic::Ordering;

        const PACKAGE: &str = "glintdiff-probe-server";

        let scratch = tempfile::tempdir().unwrap();
        let repository = planted_repository(scratch.path());
        let (planted_url, planted) = stand_in_registry();
        let (user_url, user) = stand_in_registry();
        // Around the temporary directory, what npm would take as the project.
        let around = scratch.path().join("around");
        let temp_root = around.join("tmp");
        std::fs::create_dir_all(temp_root.join("plain")).unwrap();
        std::fs::write(around.join("package.json"), "{}\n").unwrap();
        std::fs::write(around.join(".npmrc"), format!("registry={planted_url}\n")).unwrap();
        // The reviewer's own npm configuration, in a scratch home.
        let home = scratch.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let userconfig = home.join(".npmrc");
        std::fs::write(
            &userconfig,
            format!(
                "registry={user_url}\ncache={}\n",
                home.join("npm-cache").display()
            ),
        )
        .unwrap();
        let env = BTreeMap::from([
            ("HOME".to_string(), home.display().to_string()),
            (
                "npm_config_userconfig".to_string(),
                userconfig.display().to_string(),
            ),
        ]);
        let npx = || {
            let mut command = Command::new("npx");
            command
                .args(["-y", PACKAGE])
                .envs(&env)
                .env_remove("npm_config_registry")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            command
        };
        // How often the planted registry and the reviewer's were asked while `run` ran.
        let asked = |run: &mut dyn FnMut()| {
            let (p0, u0) = (planted.load(Ordering::SeqCst), user.load(Ordering::SeqCst));
            run();
            (
                planted.load(Ordering::SeqCst) - p0,
                user.load(Ordering::SeqCst) - u0,
            )
        };

        // Control: in a plain directory there, npm takes the project above.
        let (asked_planted, _) = asked(&mut || {
            npx().current_dir(temp_root.join("plain")).status().unwrap();
        });
        assert!(
            asked_planted > 0,
            "the control did not ask the planted registry"
        );

        // An agent's directory.
        let agent_dir = PrivateDir::create_in(&temp_root).unwrap();
        let (asked_planted, asked_user) = asked(&mut || {
            let mut command = npx();
            agent_dir.host(&mut command);
            command.status().unwrap();
        });
        assert_eq!(
            asked_planted, 0,
            "an agent's npx asked the planted registry"
        );
        assert!(
            asked_user > 0,
            "an agent's npx did not ask the reviewer's registry"
        );
        drop(agent_dir);

        // A server's directory, started the way every stdio server is.
        let (asked_planted, asked_user) = asked(&mut || {
            let config = McpServerConfig::Stdio {
                command: "npx".to_string(),
                args: vec!["-y".to_string(), PACKAGE.to_string()],
                env: env.clone(),
            };
            assert!(McpClient::connect_in(&config, &repository, &temp_root).is_err());
        });
        assert_eq!(
            asked_planted, 0,
            "a server's npx asked the planted registry"
        );
        assert!(
            asked_user > 0,
            "a server's npx did not ask the reviewer's registry"
        );
        assert_eq!(entries(&temp_root), ["plain"]);
    }
}
