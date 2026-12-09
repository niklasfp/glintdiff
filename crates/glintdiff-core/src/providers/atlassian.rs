//! Read-only Atlassian (Jira + linked Confluence) provider implementations:
//! - [`AtlassianMcpProvider`]: first-class default backend via [`crate::mcp_client::McpClient`]
//!   (supports Atlassian's official Remote MCP server as well as community Jira/Confluence MCP servers).
//! - [`JiraRestProvider`]: fallback direct REST backend supporting both Jira Cloud
//!   (`email + API token` Basic auth on REST API v3 with ADF conversion) and Jira Data Center
//!   (`PAT` Bearer auth on REST API v2).

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
use serde_json::{Value, json};

use crate::config::{AtlassianConfig, McpServerConfig, resolve_secret_spec};
use crate::error::{CoreError, Result};
use crate::issues::state::jira_state;
use crate::issues::{
    IssueId, IssueLink, extract_acceptance_criteria_section, parse_tasks, url_host,
};
use crate::mcp_client::{McpClient, McpToolInfo};
use crate::providers::error::{ProviderError, ProviderErrorKind};
use crate::providers::{IssueInfo, IssueTrackerProvider, LinkedDocument};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);

/// The host of a provider's base URL, for a failure that names it.
fn host_of(url: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
}

/// First-class Atlassian MCP provider (Jira tickets + linked Confluence specs).
pub struct AtlassianMcpProvider {
    server_config: McpServerConfig,
    base_url: Option<String>,
    /// The repository under review, which a stdio server is never started in.
    repository: PathBuf,
}

impl AtlassianMcpProvider {
    pub fn new(
        server_config: McpServerConfig,
        base_url: Option<String>,
        repository: &Path,
    ) -> Self {
        Self {
            server_config,
            base_url: base_url.map(|u| u.trim_end_matches('/').to_string()),
            repository: repository.to_path_buf(),
        }
    }

    fn find_tool<'a>(tools: &'a [McpToolInfo], candidates: &[&str]) -> Option<&'a str> {
        for cand in candidates {
            if let Some(t) = tools.iter().find(|t| t.name.eq_ignore_ascii_case(cand)) {
                return Some(t.name.as_str());
            }
        }
        None
    }

    fn discover_cloud_id(&self, client: &mut McpClient, tools: &[McpToolInfo]) -> Option<String> {
        let tool = Self::find_tool(
            tools,
            &[
                "getAccessibleAtlassianResources",
                "get_accessible_atlassian_resources",
            ],
        )?;
        let res = client.call_tool(tool, json!({})).ok()?;
        let val = res.parse_json_value().ok()?;
        let resources = val
            .as_array()
            .or_else(|| val.get("resources").and_then(Value::as_array))?;

        // Match configured base_url if present, otherwise use the first accessible site.
        if let Some(ref wanted_base) = self.base_url {
            for r in resources {
                if let Some(u) = r.get("url").and_then(Value::as_str)
                    && u.trim_end_matches('/').eq_ignore_ascii_case(wanted_base)
                    && let Some(id) = r.get("id").and_then(Value::as_str)
                {
                    return Some(id.to_string());
                }
            }
        }
        resources
            .first()
            .and_then(|r| r.get("id"))
            .and_then(Value::as_str)
            .map(ToString::to_string)
    }
}

impl IssueTrackerProvider for AtlassianMcpProvider {
    fn provider_name(&self) -> &'static str {
        "atlassian-mcp"
    }

    fn fetch_issue(&self, issue_key: &str) -> Result<Option<IssueInfo>> {
        let mut client = McpClient::connect(&self.server_config, &self.repository)?;
        let tools = client.list_tools()?;

        let issue_tool = Self::find_tool(
            &tools,
            &[
                "getJiraIssue",
                "jira_get_issue",
                "get_jira_issue",
                "getIssue",
            ],
        )
        .ok_or_else(|| {
            CoreError::Mcp(
                "Atlassian MCP server does not expose a Jira get-issue tool (e.g. 'getJiraIssue')"
                    .to_string(),
            )
        })?
        .to_string();

        let cloud_id = self.discover_cloud_id(&mut client, &tools);

        let mut args = json!({
            "issueIdOrKey": issue_key,
            "issue_key": issue_key,
            "issueKey": issue_key,
        });
        if let Some(ref cid) = cloud_id {
            args["cloudId"] = json!(cid);
        }

        let res = match client.call_tool(&issue_tool, args) {
            Ok(r) => r,
            Err(CoreError::Mcp(msg))
                if msg.contains("404") || msg.to_ascii_lowercase().contains("not found") =>
            {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };

        let val = res.parse_json_value()?;
        let mut issue = normalize_jira_issue(
            issue_key,
            &val,
            self.provider_name(),
            self.base_url.as_deref(),
        );

        // Best-effort fetch of remote issue links (e.g., linked Confluence specs).
        if let Some(links_tool) = Self::find_tool(
            &tools,
            &[
                "getJiraIssueRemoteIssueLinks",
                "jira_get_issue_remote_links",
                "get_jira_issue_remote_links",
            ],
        ) {
            let mut link_args = json!({
                "issueIdOrKey": issue_key,
                "issue_key": issue_key,
            });
            if let Some(ref cid) = cloud_id {
                link_args["cloudId"] = json!(cid);
            }
            if let Ok(link_res) = client.call_tool(links_tool, link_args)
                && let Ok(link_val) = link_res.parse_json_value()
            {
                let docs = parse_remote_links(&link_val);
                merge_linked_docs(&mut issue.linked_docs, docs);
            }
        }

        // Best-effort Confluence page excerpt hydration for linked Confluence docs.
        if let Some(conf_tool) = Self::find_tool(
            &tools,
            &[
                "getConfluencePage",
                "confluence_get_page",
                "get_confluence_page",
            ],
        ) {
            for doc in &mut issue.linked_docs {
                if doc.excerpt_md.is_some() {
                    continue;
                }
                let Some(page_id) = extract_confluence_page_id(&doc.url) else {
                    continue;
                };
                let mut page_args = json!({
                    "pageId": page_id,
                    "page_id": page_id,
                    "contentFormat": "markdown"
                });
                if let Some(ref cid) = cloud_id {
                    page_args["cloudId"] = json!(cid);
                }
                if let Ok(page_res) = client.call_tool(conf_tool, page_args) {
                    if let Ok(page_val) = page_res.parse_json_value() {
                        if let Some(excerpt) = extract_confluence_excerpt(&page_val) {
                            doc.excerpt_md = Some(excerpt);
                        }
                    } else {
                        let txt = page_res.text_content();
                        if !txt.trim().is_empty() {
                            doc.excerpt_md = Some(truncate_md(txt.trim(), 500));
                        }
                    }
                }
            }
        }

        Ok(Some(issue))
    }
}

/// Direct Jira REST API fallback supporting Jira Cloud (email + API token, v3) and
/// Jira Data Center / Server (PAT Bearer auth, v2).
pub struct JiraRestProvider {
    client: Client,
    base_url: String,
    auth: JiraRestAuth,
}

#[derive(Clone, Debug)]
enum JiraRestAuth {
    /// Jira Cloud (`email + API token` -> Basic auth + REST API v3).
    CloudBasic { email: String, token: String },
    /// Jira Data Center / Server (`PAT` -> Bearer auth + REST API v2).
    DataCenterPat { token: String },
}

impl JiraRestProvider {
    /// Builds a direct Jira REST provider from [`AtlassianConfig`].
    pub fn from_config(cfg: &AtlassianConfig) -> Result<Self> {
        let base_url = cfg
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                CoreError::Config(
                    "Atlassian REST backend requires `atlassian.base_url` in config.toml"
                        .to_string(),
                )
            })?
            .to_string();

        let token = cfg
            .token_env
            .as_deref()
            .and_then(resolve_secret_spec)
            .or_else(|| resolve_secret_spec("JIRA_API_TOKEN"))
            .or_else(|| resolve_secret_spec("ATLASSIAN_API_TOKEN"))
            .ok_or_else(|| {
                CoreError::Config(
                    "Atlassian REST backend requires a token via `atlassian.token_env` or $JIRA_API_TOKEN"
                        .to_string(),
                )
            })?;

        let auth = match cfg
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(email) => JiraRestAuth::CloudBasic {
                email: email.to_string(),
                token,
            },
            None => JiraRestAuth::DataCenterPat { token },
        };

        Self::new(base_url, auth)
    }

    /// Creates a Jira Cloud provider explicitly (useful for tests).
    pub fn cloud(base_url: String, email: String, token: String) -> Result<Self> {
        Self::new(base_url, JiraRestAuth::CloudBasic { email, token })
    }

    /// Creates a Jira Data Center / Server PAT provider explicitly (useful for tests).
    pub fn data_center(base_url: String, token: String) -> Result<Self> {
        Self::new(base_url, JiraRestAuth::DataCenterPat { token })
    }

    fn new(base_url: String, auth: JiraRestAuth) -> Result<Self> {
        let client = Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .user_agent(format!("glintdiff/{}", crate::APP_VERSION))
            .build()
            .map_err(|e| CoreError::Http(format!("build Jira HTTP client: {e}")))?;
        Ok(Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            auth,
        })
    }

    fn api_version(&self) -> &'static str {
        match self.auth {
            JiraRestAuth::CloudBasic { .. } => "3",
            JiraRestAuth::DataCenterPat { .. } => "2",
        }
    }

    fn headers(&self) -> Result<HeaderMap> {
        let mut map = HeaderMap::new();
        map.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let auth_val = match &self.auth {
            JiraRestAuth::CloudBasic { email, token } => {
                let encoded = base64_encode(format!("{email}:{token}").as_bytes());
                format!("Basic {encoded}")
            }
            JiraRestAuth::DataCenterPat { token } => format!("Bearer {token}"),
        };
        let header = HeaderValue::from_str(&auth_val)
            .map_err(|e| CoreError::Config(format!("invalid Jira auth header: {e}")))?;
        map.insert(AUTHORIZATION, header);
        Ok(map)
    }

    fn get_json(&self, url: &str) -> Result<Option<Value>> {
        let resp = self
            .client
            .get(url)
            .headers(self.headers()?)
            .send()
            .map_err(|e| CoreError::Http(format!("Jira GET {url}: {e}")))?;
        let status = resp.status();
        if status.as_u16() == 404 {
            return Ok(None);
        }
        let text = resp
            .text()
            .map_err(|e| CoreError::Http(format!("Jira read body {url}: {e}")))?;
        if !status.is_success() {
            let message = format!(
                "Jira API GET {url} returned {}: {}",
                status.as_u16(),
                truncate_md(text.trim(), 200)
            );
            // A refused login is the one failure this backend can name beyond its sentence.
            if status.as_u16() == 401 {
                return Err(CoreError::ProviderRequest(ProviderError {
                    provider: self.provider_name().to_string(),
                    host: host_of(&self.base_url),
                    kind: ProviderErrorKind::Unauthenticated,
                    retry_at: None,
                    message,
                }));
            }
            return Err(CoreError::Provider(message));
        }
        let parsed = serde_json::from_str(&text)
            .map_err(|e| CoreError::Provider(format!("invalid Jira JSON from {url}: {e}")))?;
        Ok(Some(parsed))
    }
}

impl IssueTrackerProvider for JiraRestProvider {
    fn provider_name(&self) -> &'static str {
        match self.auth {
            JiraRestAuth::CloudBasic { .. } => "jira-cloud-rest",
            JiraRestAuth::DataCenterPat { .. } => "jira-dc-rest",
        }
    }

    fn fetch_issue(&self, issue_key: &str) -> Result<Option<IssueInfo>> {
        let ver = self.api_version();
        let issue_url = format!("{}/rest/api/{ver}/issue/{issue_key}", self.base_url);
        let Some(val) = self.get_json(&issue_url)? else {
            return Ok(None);
        };

        let mut issue =
            normalize_jira_issue(issue_key, &val, self.provider_name(), Some(&self.base_url));

        let remote_links_url = format!(
            "{}/rest/api/{ver}/issue/{issue_key}/remotelink",
            self.base_url
        );
        if let Ok(Some(links_val)) = self.get_json(&remote_links_url) {
            merge_linked_docs(&mut issue.linked_docs, parse_remote_links(&links_val));
        }

        Ok(Some(issue))
    }
}

/// Normalizes a Jira REST v2/v3 or Atlassian MCP issue JSON object into [`IssueInfo`].
pub(crate) fn normalize_jira_issue(
    requested_key: &str,
    val: &Value,
    provider: &str,
    base_url: Option<&str>,
) -> IssueInfo {
    let fields = val.get("fields").unwrap_or(val);
    let key = val
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or(requested_key)
        .to_string();

    let url = val
        .get("url")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| base_url.map(|b| format!("{}/browse/{key}", b.trim_end_matches('/'))))
        .or_else(|| {
            val.get("self")
                .and_then(Value::as_str)
                .and_then(|self_url| {
                    self_url
                        .split("/rest/api/")
                        .next()
                        .map(|origin| format!("{origin}/browse/{key}"))
                })
        })
        .unwrap_or_default();

    let title = fields
        .get("summary")
        .or_else(|| val.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("(untitled issue)")
        .to_string();

    let status_name = fields
        .pointer("/status/name")
        .or_else(|| fields.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("Unknown");
    let state = jira_state(
        fields
            .pointer("/status/statusCategory/key")
            .and_then(Value::as_str),
        status_name,
        fields
            .pointer("/resolution/name")
            .or_else(|| fields.get("resolution"))
            .and_then(Value::as_str),
    );

    let description_md = match fields.get("description") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Object(_)) => adf_to_markdown(fields.get("description").unwrap()),
        _ => String::new(),
    };

    let acceptance_criteria_md = fields
        .get("acceptance_criteria")
        .or_else(|| fields.get("acceptanceCriteria"))
        .and_then(|v| match v {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Value::Object(_) => {
                let md = adf_to_markdown(v);
                if md.is_empty() { None } else { Some(md) }
            }
            _ => None,
        })
        .or_else(|| extract_acceptance_criteria_section(&description_md));

    let mut linked_docs = Vec::new();
    if let Some(links) = val
        .get("remoteLinks")
        .or_else(|| val.get("linked_docs"))
        .or_else(|| fields.get("remotelinks"))
    {
        merge_linked_docs(&mut linked_docs, parse_remote_links(links));
    }

    let host = url_host(&url)
        .or_else(|| base_url.and_then(url_host))
        .unwrap_or_default()
        .to_string();
    let name_of = |v: &Value| {
        v.get("displayName")
            .or_else(|| v.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let time = |key: &str| {
        fields
            .get(key)
            .and_then(Value::as_str)
            .and_then(parse_jira_time)
    };
    let mut issue = IssueInfo::new(IssueId::jira(&host, &key), key, provider, url, title, state);
    issue.type_name = fields
        .pointer("/issuetype/name")
        .and_then(Value::as_str)
        .map(str::to_string);
    issue.tasks = parse_tasks(&description_md);
    issue.description_md = description_md;
    issue.acceptance_criteria_md = acceptance_criteria_md;
    issue.linked_docs = linked_docs;
    issue.labels = fields
        .get("labels")
        .and_then(Value::as_array)
        .map(|labels| {
            labels
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    issue.assignees = fields
        .get("assignee")
        .and_then(name_of)
        .into_iter()
        .collect();
    issue.author = fields.get("reporter").and_then(name_of);
    if let Some(parent) = fields.get("parent")
        && let Some(parent_key) = parent.get("key").and_then(Value::as_str)
    {
        issue.parent = Some(IssueLink {
            display_key: parent_key.to_string(),
            url: base_url
                .map(|b| format!("{}/browse/{parent_key}", b.trim_end_matches('/')))
                .unwrap_or_default(),
            title: parent
                .pointer("/fields/summary")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            state: None,
        });
    }
    issue.comment_count = fields.pointer("/comment/total").and_then(Value::as_u64);
    // No comment is read here; any the issue has are left out.
    issue.comment_cut = issue.comment_count.is_some_and(|n| n > 0);
    issue.created_at = time("created");
    issue.updated_at = time("updated");
    issue
}

/// Jira's timestamps: RFC 3339, or its own `2026-01-02T03:04:05.000+0000`.
fn parse_jira_time(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .or_else(|_| DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

/// Converts Atlassian Document Format (ADF) JSON into clean Markdown text.
pub fn adf_to_markdown(node: &Value) -> String {
    let mut out = String::new();
    render_adf_node(node, &mut out, 0);
    out.trim().to_string()
}

fn render_adf_node(node: &Value, out: &mut String, list_depth: usize) {
    let kind = node.get("type").and_then(Value::as_str).unwrap_or("");
    let children = node.get("content").and_then(Value::as_array);

    match kind {
        "doc" => {
            if let Some(kids) = children {
                for child in kids {
                    render_adf_node(child, out, list_depth);
                }
            }
        }
        "heading" => {
            let level = node
                .pointer("/attrs/level")
                .and_then(Value::as_u64)
                .unwrap_or(2)
                .clamp(1, 6) as usize;
            if !out.is_empty() && !out.ends_with("\n\n") {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push('\n');
            }
            out.push_str(&"#".repeat(level));
            out.push(' ');
            if let Some(kids) = children {
                for child in kids {
                    render_adf_node(child, out, list_depth);
                }
            }
            out.push_str("\n\n");
        }
        "paragraph" => {
            if let Some(kids) = children {
                for child in kids {
                    render_adf_node(child, out, list_depth);
                }
            }
            if list_depth == 0 {
                out.push_str("\n\n");
            } else {
                out.push('\n');
            }
        }
        "bulletList" | "orderedList" => {
            if let Some(kids) = children {
                for (i, child) in kids.iter().enumerate() {
                    let indent = "  ".repeat(list_depth);
                    if kind == "orderedList" {
                        out.push_str(&format!("{indent}{}. ", i + 1));
                    } else {
                        out.push_str(&format!("{indent}- "));
                    }
                    render_adf_node(child, out, list_depth + 1);
                }
            }
            if list_depth == 0 {
                out.push('\n');
            }
        }
        "listItem" => {
            if let Some(kids) = children {
                for child in kids {
                    render_adf_node(child, out, list_depth);
                }
            }
        }
        "codeBlock" => {
            let lang = node
                .pointer("/attrs/language")
                .and_then(Value::as_str)
                .unwrap_or("");
            out.push_str(&format!("```{lang}\n"));
            if let Some(kids) = children {
                for child in kids {
                    render_adf_node(child, out, list_depth);
                }
            }
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str("```\n\n");
        }
        "hardBreak" => out.push('\n'),
        "inlineCard" => {
            if let Some(url) = node.pointer("/attrs/url").and_then(Value::as_str) {
                out.push_str(url);
            }
        }
        "text" => {
            if let Some(t) = node.get("text").and_then(Value::as_str) {
                let mut formatted = t.to_string();
                if let Some(marks) = node.get("marks").and_then(Value::as_array) {
                    for mark in marks {
                        match mark.get("type").and_then(Value::as_str) {
                            Some("code") => formatted = format!("`{formatted}`"),
                            Some("strong") => formatted = format!("**{formatted}**"),
                            Some("em") => formatted = format!("*{formatted}*"),
                            Some("link") => {
                                if let Some(href) =
                                    mark.pointer("/attrs/href").and_then(Value::as_str)
                                {
                                    formatted = format!("[{formatted}]({href})");
                                }
                            }
                            _ => {}
                        }
                    }
                }
                out.push_str(&formatted);
            }
        }
        _ => {
            if let Some(kids) = children {
                for child in kids {
                    render_adf_node(child, out, list_depth);
                }
            }
        }
    }
}

fn parse_remote_links(val: &Value) -> Vec<LinkedDocument> {
    let Some(arr) = val
        .as_array()
        .or_else(|| val.get("remoteLinks").and_then(Value::as_array))
        .or_else(|| val.get("links").and_then(Value::as_array))
    else {
        return Vec::new();
    };

    arr.iter()
        .filter_map(|item| {
            let obj = item.get("object").unwrap_or(item);
            let url = obj.get("url").and_then(Value::as_str)?.trim().to_string();
            if url.is_empty() {
                return None;
            }
            let title = obj
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(&url)
                .to_string();
            let excerpt_md = obj
                .get("excerpt_md")
                .or_else(|| obj.get("summary"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            Some(LinkedDocument {
                title,
                url,
                excerpt_md,
            })
        })
        .collect()
}

fn merge_linked_docs(target: &mut Vec<LinkedDocument>, incoming: Vec<LinkedDocument>) {
    for doc in incoming {
        if !target.iter().any(|existing| existing.url == doc.url) {
            target.push(doc);
        }
    }
}

fn extract_confluence_page_id(url: &str) -> Option<String> {
    let idx = url.find("/pages/")?;
    let after = &url[idx + "/pages/".len()..];
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

fn extract_confluence_excerpt(val: &Value) -> Option<String> {
    let raw = val
        .pointer("/body/storage/value")
        .or_else(|| val.pointer("/body/atlas_doc_format/value"))
        .or_else(|| val.get("body"))
        .or_else(|| val.get("content"))
        .and_then(Value::as_str)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(truncate_md(trimmed, 500))
    }
}

fn truncate_md(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// Minimal pure-Rust RFC 4648 Base64 encoder (used for Jira Cloud Basic authentication).
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    #[test]
    fn converts_adf_to_markdown_and_extracts_acceptance_criteria() {
        let adf = json!({
            "type": "doc",
            "version": 1,
            "content": [
                {
                    "type": "heading",
                    "attrs": { "level": 2 },
                    "content": [{ "type": "text", "text": "Overview" }]
                },
                {
                    "type": "paragraph",
                    "content": [
                        { "type": "text", "text": "Harden " },
                        { "type": "text", "text": "verify_token", "marks": [{ "type": "code" }] }
                    ]
                },
                {
                    "type": "heading",
                    "attrs": { "level": 2 },
                    "content": [{ "type": "text", "text": "Acceptance Criteria" }]
                },
                {
                    "type": "bulletList",
                    "content": [
                        {
                            "type": "listItem",
                            "content": [{
                                "type": "paragraph",
                                "content": [{ "type": "text", "text": "Reject expired JWTs" }]
                            }]
                        }
                    ]
                }
            ]
        });

        let md = adf_to_markdown(&adf);
        assert!(md.contains("## Overview"));
        assert!(md.contains("`verify_token`"));
        let ac = extract_acceptance_criteria_section(&md).expect("AC extracted");
        assert!(ac.contains("- Reject expired JWTs"));
    }

    #[test]
    fn jira_cloud_and_data_center_rest_providers_fetch_issues_and_remote_links() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let server = thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]);
                let first_line = raw.lines().next().unwrap_or("");

                let body = if first_line.starts_with("GET /rest/api/3/issue/PROJ-10 ") {
                    assert!(raw.to_ascii_lowercase().contains("authorization: basic "));
                    json!({
                        "key": "PROJ-10",
                        "fields": {
                            "summary": "Cloud auth hardening",
                            "status": {
                                "name": "In Progress",
                                "statusCategory": { "key": "indeterminate" }
                            },
                            "issuetype": { "name": "Story" },
                            "labels": ["auth"],
                            "assignee": { "displayName": "Dana Doe" },
                            "created": "2026-01-02T03:04:05.000+0000",
                            "description": {
                                "type": "doc",
                                "content": [{
                                    "type": "paragraph",
                                    "content": [{ "type": "text", "text": "Cloud ADF description." }]
                                }]
                            }
                        }
                    })
                    .to_string()
                } else if first_line.starts_with("GET /rest/api/3/issue/PROJ-10/remotelink") {
                    json!([{
                        "object": {
                            "title": "Auth Design Spec",
                            "url": "https://acme.atlassian.net/wiki/spaces/ENG/pages/12345/Auth+Spec"
                        }
                    }])
                    .to_string()
                } else if first_line.starts_with("GET /rest/api/2/issue/DC-5 ") {
                    assert!(
                        raw.to_ascii_lowercase()
                            .contains("authorization: bearer pat-secret")
                    );
                    json!({
                        "key": "DC-5",
                        "fields": {
                            "summary": "DC ticket",
                            "status": { "name": "Code Review" },
                            "description": "Plain text description\n\n## Acceptance Criteria\n- Passes CI"
                        }
                    })
                    .to_string()
                } else {
                    "[]".to_string()
                };

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let cloud =
            JiraRestProvider::cloud(base_url.clone(), "dev@acme.com".into(), "api-tok".into())
                .unwrap();
        let issue = cloud.fetch_issue("PROJ-10").unwrap().expect("cloud issue");
        assert_eq!(issue.backend, "jira-cloud-rest");
        assert_eq!(
            issue.id,
            crate::issues::IssueId::jira(&addr.ip().to_string(), "PROJ-10")
        );
        assert_eq!(issue.state.category, crate::issues::StateCategory::Started);
        assert_eq!(issue.type_name.as_deref(), Some("Story"));
        assert_eq!(issue.labels, ["auth"]);
        assert_eq!(issue.assignees, ["Dana Doe"]);
        assert!(issue.created_at.is_some());
        assert_eq!(issue.title, "Cloud auth hardening");
        assert_eq!(issue.state.label(), "In Progress");
        assert_eq!(issue.description_md, "Cloud ADF description.");
        assert_eq!(issue.linked_docs.len(), 1);
        assert_eq!(issue.linked_docs[0].title, "Auth Design Spec");

        let dc = JiraRestProvider::data_center(base_url, "pat-secret".into()).unwrap();
        let dc_issue = dc.fetch_issue("DC-5").unwrap().expect("dc issue");
        assert_eq!(dc_issue.backend, "jira-dc-rest");
        assert_eq!(
            dc_issue.acceptance_criteria_md.as_deref(),
            Some("- Passes CI")
        );

        server.join().unwrap();
    }

    #[test]
    fn a_jira_401_is_unauthenticated_and_names_its_provider_and_host() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let body = r#"{"errorMessages":["Unauthorized"]}"#;
                let resp = format!(
                    "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let cloud =
            JiraRestProvider::cloud(base_url.clone(), "dev@acme.com".into(), "api-tok".into())
                .unwrap();
        let dc = JiraRestProvider::data_center(base_url, "pat-secret".into()).unwrap();
        for (provider_name, provider) in [("jira-cloud-rest", cloud), ("jira-dc-rest", dc)] {
            let error = provider.fetch_issue("PROJ-1").unwrap_err();
            let failure = error.provider_error().expect("a typed provider failure");
            assert_eq!(failure.kind, ProviderErrorKind::Unauthenticated);
            assert_eq!(failure.provider, provider_name);
            assert_eq!(failure.host.as_deref(), Some("127.0.0.1"));
            assert!(
                failure.message.contains("returned 401"),
                "{}",
                failure.message
            );
        }
        server.join().unwrap();
    }

    #[test]
    fn atlassian_mcp_provider_fetches_jira_issue_and_confluence_excerpt() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}/mcp");

        let server = thread::spawn(move || {
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let raw = String::from_utf8_lossy(&buf[..n]);
                if raw.starts_with("DELETE ") {
                    let _ = stream.write_all(
                        b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    break;
                }
                let body = raw.split("\r\n\r\n").nth(1).unwrap_or("");
                let req: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let Some(id) = req.get("id").cloned() else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                };

                let rpc = match method {
                    "initialize" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": "2025-03-26",
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "atlassian-mcp-mock" }
                        }
                    }),
                    "tools/list" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [
                                { "name": "getAccessibleAtlassianResources" },
                                { "name": "getJiraIssue" },
                                { "name": "getJiraIssueRemoteIssueLinks" },
                                { "name": "getConfluencePage" }
                            ]
                        }
                    }),
                    "tools/call" => {
                        let tool = req
                            .pointer("/params/name")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let payload = match tool {
                            "getAccessibleAtlassianResources" => json!([{
                                "id": "cloud-123",
                                "url": "https://acme.atlassian.net"
                            }]),
                            "getJiraIssue" => json!({
                                "key": "PROJ-42",
                                "fields": {
                                    "summary": "MCP Jira spec",
                                    "status": { "name": "In Review" },
                                    "description": "Implement OAuth check."
                                }
                            }),
                            "getJiraIssueRemoteIssueLinks" => json!([{
                                "object": {
                                    "title": "OAuth RFC",
                                    "url": "https://acme.atlassian.net/wiki/spaces/ENG/pages/98765/OAuth+RFC"
                                }
                            }]),
                            "getConfluencePage" => json!({
                                "body": "All tokens must be validated with strict clock skew."
                            }),
                            _ => json!({}),
                        };
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{ "type": "text", "text": payload.to_string() }]
                            }
                        })
                    }
                    _ => json!({"jsonrpc":"2.0","id":id,"result":{}}),
                };

                let text = rpc.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let provider = AtlassianMcpProvider::new(
            McpServerConfig::StreamableHttp {
                url,
                bearer_token_env: None,
                headers: BTreeMap::new(),
            },
            Some("https://acme.atlassian.net".into()),
            Path::new("/acme/platform"),
        );
        let issue = provider.fetch_issue("PROJ-42").unwrap().expect("MCP issue");
        assert_eq!(issue.backend, "atlassian-mcp");
        assert_eq!(issue.title, "MCP Jira spec");
        assert_eq!(issue.url, "https://acme.atlassian.net/browse/PROJ-42");
        assert_eq!(issue.linked_docs.len(), 1);
        assert_eq!(
            issue.linked_docs[0].excerpt_md.as_deref(),
            Some("All tokens must be validated with strict clock skew.")
        );

        let _ = server;
    }
}
