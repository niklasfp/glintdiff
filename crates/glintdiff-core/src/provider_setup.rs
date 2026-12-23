//! Frontend-neutral provider setup form shared by `glintdiff-tui` and `glintdiff-gui`.
//!
//! The config file keeps a provider backend, a server name, and a separate `[mcp_servers]`
//! table. This module presents that as one question per provider — "how do you connect?" — and
//! exposes only the fields the chosen [`ConnectionMethod`] actually uses, so both frontends
//! render the same rows, labels, and hints and write identical config.

use std::collections::BTreeMap;

use crate::assistant_setup::program_name;
use crate::config::{
    AppConfig, AtlassianBackend, GitHubBackend, McpServerConfig, SecretStatus, secret_spec_status,
};

/// An external service GlintDiff can pull review context from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProviderKind {
    GitHub,
    Atlassian,
}

impl ProviderKind {
    pub const ALL: [Self; 2] = [Self::GitHub, Self::Atlassian];

    pub fn title(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::Atlassian => "Atlassian (Jira & Confluence)",
        }
    }

    /// One-line description of what the provider is used for.
    pub fn purpose(self) -> &'static str {
        match self {
            Self::GitHub => "Pull requests, checks and review comments",
            Self::Atlassian => "Linked Jira issues and Confluence pages",
        }
    }

    /// Stable identifier used in element keys and config field names.
    pub fn key(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::Atlassian => "atlassian",
        }
    }

    /// Connection methods offered for this provider, in display order.
    pub fn methods(self) -> &'static [ConnectionMethod] {
        match self {
            Self::GitHub => &[ConnectionMethod::GhCli, ConnectionMethod::Mcp],
            Self::Atlassian => &[
                ConnectionMethod::Off,
                ConnectionMethod::Mcp,
                ConnectionMethod::JiraRest,
            ],
        }
    }

    fn default_server_name(self) -> &'static str {
        self.key()
    }
}

/// How a provider reaches its service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConnectionMethod {
    /// Provider disabled.
    Off,
    /// `gh` CLI session or a token against the GitHub REST/GraphQL API.
    GhCli,
    /// Direct Jira Cloud / Data Center REST API.
    JiraRest,
    /// An MCP server: a local command (stdio) or a URL (Streamable HTTP).
    Mcp,
}

impl ConnectionMethod {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::GhCli => "gh CLI / REST",
            Self::JiraRest => "Jira REST API",
            Self::Mcp => "MCP server",
        }
    }

    /// Compact label for segmented controls.
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::GhCli => "gh CLI",
            Self::JiraRest => "REST",
            Self::Mcp => "MCP",
        }
    }
}

/// One editable row of a provider's setup form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SetupField {
    Method,
    GitHubHost,
    McpServer,
    McpToken,
    BaseUrl,
    Email,
    Token,
}

impl SetupField {
    /// Every free-text field (everything except the method picker).
    pub const TEXT_FIELDS: [Self; 6] = [
        Self::GitHubHost,
        Self::McpServer,
        Self::McpToken,
        Self::BaseUrl,
        Self::Email,
        Self::Token,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Method => "method",
            Self::GitHubHost => "host",
            Self::McpServer => "mcp-server",
            Self::McpToken => "mcp-token",
            Self::BaseUrl => "base-url",
            Self::Email => "email",
            Self::Token => "token",
        }
    }

    /// Whether the field holds a secret *reference* (env var name or `keychain:<service>`).
    pub fn is_secret(self) -> bool {
        matches!(self, Self::McpToken | Self::Token)
    }
}

/// Display metadata for a [`SetupField`] in the context of a provider and method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldInfo {
    pub label: &'static str,
    /// Short explanation shown next to the field.
    pub hint: &'static str,
    /// Example value shown while the field is empty.
    pub placeholder: &'static str,
}

/// Draft connection settings for one provider.
///
/// Values for methods other than the selected one are kept so switching back and forth never
/// loses what was typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderSetup {
    pub kind: ProviderKind,
    pub method: ConnectionMethod,
    pub host: String,
    pub token: String,
    /// Command line that starts the server, or its `http(s)://` URL.
    pub mcp_server: String,
    pub mcp_token: String,
    pub base_url: String,
    pub email: String,
    server_name: String,
    original_entry: Option<McpServerConfig>,
    /// The server `mcp_token` is for. It never goes to another one.
    token_of: String,
}

impl ProviderSetup {
    /// Derives the form from the current configuration.
    pub fn from_config(kind: ProviderKind, cfg: &AppConfig) -> Self {
        let configured_name = match kind {
            ProviderKind::GitHub => cfg.github.mcp_server.as_deref(),
            ProviderKind::Atlassian => cfg.atlassian.mcp_server.as_deref(),
        };
        let server_name = configured_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(kind.default_server_name())
            .to_string();
        let entry = cfg.mcp_servers.get(&server_name).cloned();

        let mut setup = Self {
            kind,
            method: ConnectionMethod::Off,
            host: String::new(),
            token: String::new(),
            mcp_server: String::new(),
            mcp_token: String::new(),
            base_url: String::new(),
            email: String::new(),
            server_name,
            original_entry: entry.clone(),
            token_of: String::new(),
        };

        if let Some(entry) = &entry {
            setup.mcp_server = server_line(entry);
        }
        if let Some(McpServerConfig::StreamableHttp {
            bearer_token_env, ..
        }) = &entry
        {
            setup.mcp_token = bearer_token_env.clone().unwrap_or_default();
        }
        setup.token_of.clone_from(&setup.mcp_server);

        match kind {
            ProviderKind::GitHub => {
                setup.host = cfg.github.host.clone().unwrap_or_default();
                setup.token = cfg.github.token_env.clone().unwrap_or_default();
                setup.method = match cfg.github.backend {
                    GitHubBackend::GhCliOrRest => ConnectionMethod::GhCli,
                    GitHubBackend::Mcp => ConnectionMethod::Mcp,
                };
            }
            ProviderKind::Atlassian => {
                setup.base_url = cfg.atlassian.base_url.clone().unwrap_or_default();
                setup.email = cfg.atlassian.email.clone().unwrap_or_default();
                setup.token = cfg.atlassian.token_env.clone().unwrap_or_default();
                let has_base = !setup.base_url.trim().is_empty();
                setup.method = match (cfg.atlassian.backend, &entry) {
                    (AtlassianBackend::Mcp, Some(_)) => ConnectionMethod::Mcp,
                    _ if has_base => ConnectionMethod::JiraRest,
                    _ => ConnectionMethod::Off,
                };
            }
        }
        setup
    }

    /// Name of the `[mcp_servers]` entry this form reads and writes.
    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// Rows to show for the selected method, starting with the method picker.
    pub fn visible_fields(&self) -> Vec<SetupField> {
        let mut fields = vec![SetupField::Method];
        match self.method {
            ConnectionMethod::Off => {}
            ConnectionMethod::GhCli => {
                fields.extend([SetupField::GitHubHost, SetupField::Token]);
            }
            ConnectionMethod::JiraRest => {
                fields.extend([SetupField::BaseUrl, SetupField::Email, SetupField::Token]);
            }
            ConnectionMethod::Mcp => {
                fields.push(SetupField::McpServer);
                if self.mcp_is_url() {
                    fields.push(SetupField::McpToken);
                }
            }
        }
        fields
    }

    pub fn field_info(&self, field: SetupField) -> FieldInfo {
        let (label, hint, placeholder) = match (field, self.kind) {
            (SetupField::Method, ProviderKind::GitHub) => {
                ("GitHub connection", "how to reach GitHub", "")
            }
            (SetupField::Method, ProviderKind::Atlassian) => {
                ("Atlassian connection", "how to reach Jira", "")
            }
            (SetupField::GitHubHost, _) => (
                "Host",
                "GitHub Enterprise hostname (optional)",
                "github.com",
            ),
            (SetupField::McpServer, ProviderKind::GitHub) => (
                "MCP server",
                "command to run, or an https:// URL",
                "github-mcp-server stdio",
            ),
            (SetupField::McpServer, ProviderKind::Atlassian) => (
                "MCP server",
                "command to run, or an https:// URL",
                "https://mcp.atlassian.com/v1/mcp",
            ),
            (SetupField::McpToken, ProviderKind::GitHub) => (
                "Bearer token env / keychain",
                "env var name or keychain:<service> (optional)",
                "GITHUB_TOKEN",
            ),
            (SetupField::McpToken, ProviderKind::Atlassian) => (
                "Bearer token env / keychain",
                "env var name or keychain:<service> (optional)",
                "ATLASSIAN_MCP_TOKEN",
            ),
            (SetupField::BaseUrl, _) => (
                "Jira base URL",
                "Jira Cloud or Data Center URL",
                "https://acme.atlassian.net",
            ),
            (SetupField::Email, _) => (
                "Email",
                "Jira Cloud account; leave blank for Data Center",
                "dev@example.com",
            ),
            (SetupField::Token, ProviderKind::GitHub) => (
                "Token env / keychain",
                "env var name or keychain:<service> (optional)",
                "GITHUB_TOKEN",
            ),
            (SetupField::Token, ProviderKind::Atlassian) => (
                "Token env / keychain",
                "env var name or keychain:<service>",
                "JIRA_API_TOKEN",
            ),
        };
        FieldInfo {
            label,
            hint,
            placeholder,
        }
    }

    /// Current value of a field. For [`SetupField::Method`] this is the method label.
    pub fn value(&self, field: SetupField) -> &str {
        match field {
            SetupField::Method => self.method.label(),
            SetupField::GitHubHost => &self.host,
            SetupField::McpServer => &self.mcp_server,
            SetupField::McpToken => &self.mcp_token,
            SetupField::BaseUrl => &self.base_url,
            SetupField::Email => &self.email,
            SetupField::Token => &self.token,
        }
    }

    /// Sets a text field (trimmed). Setting [`SetupField::Method`] is a no-op. Another MCP server
    /// gets nothing of the login of the one before ([`Self::login_removed_by`] says so); a token
    /// that is set afterwards is for the new one.
    pub fn set_value(&mut self, field: SetupField, value: &str) {
        self.put(field, value);
        // An empty field is on the way to another text.
        if field != SetupField::McpServer || self.mcp_server.is_empty() {
            return;
        }
        let old = std::mem::replace(&mut self.token_of, self.mcp_server.clone());
        if !old.is_empty() && !is_same_server(&old, &self.mcp_server) {
            // Back at the one that is stored, its token is there again.
            self.mcp_token = match self.stored_as(&self.mcp_server) {
                Some(McpServerConfig::StreamableHttp {
                    bearer_token_env, ..
                }) => bearer_token_env.clone().unwrap_or_default(),
                _ => String::new(),
            };
        }
    }

    /// The entry that is stored, when `server` is the same server.
    fn stored_as(&self, server: &str) -> Option<&McpServerConfig> {
        let stored = self.original_entry.as_ref()?;
        is_same_server(&server_line(stored), server).then_some(stored)
    }

    /// What `server` as the MCP server would take away: the login that is stored for the one
    /// there is (its environment, its headers or its token), which is for no other address and
    /// no other program. `None` when no login is lost.
    ///
    /// The desktop app asks before it applies such a change, the terminal app says it before
    /// Save.
    pub fn login_removed_by(&self, server: &str) -> Option<String> {
        let stored = self.original_entry.as_ref()?;
        if server.trim().is_empty() || self.stored_as(server).is_some() {
            return None;
        }
        let (has_login, of) = match stored {
            McpServerConfig::Stdio { env, .. } => {
                (!env.is_empty(), program_name(&server_line(stored)))
            }
            McpServerConfig::StreamableHttp {
                url,
                bearer_token_env,
                headers,
            } => (
                bearer_token_env.is_some() || !headers.is_empty(),
                server_host(url).unwrap_or_else(|| "the address before".to_string()),
            ),
        };
        has_login.then(|| format!("The login stored for {of} would be removed."))
    }

    fn put(&mut self, field: SetupField, value: &str) {
        let value = value.trim().to_string();
        match field {
            SetupField::Method => {}
            SetupField::GitHubHost => self.host = value,
            SetupField::McpServer => self.mcp_server = value,
            SetupField::McpToken => self.mcp_token = value,
            SetupField::BaseUrl => self.base_url = value,
            SetupField::Email => self.email = value,
            SetupField::Token => self.token = value,
        }
    }

    /// Index of the selected method within [`ProviderKind::methods`].
    pub fn method_index(&self) -> usize {
        self.kind
            .methods()
            .iter()
            .position(|m| *m == self.method)
            .unwrap_or(0)
    }

    pub fn set_method_index(&mut self, index: usize) {
        if let Some(method) = self.kind.methods().get(index) {
            self.method = *method;
        }
    }

    /// Moves the method selection forwards or backwards, wrapping around.
    pub fn cycle_method(&mut self, delta: i32) {
        let len = self.kind.methods().len() as i32;
        let next = (self.method_index() as i32 + delta).rem_euclid(len);
        self.set_method_index(next as usize);
    }

    /// Plain-language explanation of the selected method.
    pub fn help(&self) -> &'static str {
        match (self.method, self.kind) {
            (ConnectionMethod::Off, _) => "Jira issues are not looked up.",
            (ConnectionMethod::GhCli, _) => {
                "Uses your `gh auth login` session, or the token below when set."
            }
            (ConnectionMethod::JiraRest, _) => {
                "Calls the Jira REST API directly with an API token (Cloud) or access token (Data Center)."
            }
            (ConnectionMethod::Mcp, _) => {
                "Enter the command that starts the MCP server, or its URL if it is hosted."
            }
        }
    }

    /// What is still missing before the selected method can work, if anything.
    pub fn problem(&self) -> Option<&'static str> {
        match self.method {
            ConnectionMethod::Mcp if self.mcp_server.trim().is_empty() => {
                Some("Enter a command or URL to finish setup.")
            }
            ConnectionMethod::JiraRest if self.base_url.trim().is_empty() => {
                Some("Enter your Jira base URL to finish setup.")
            }
            _ => None,
        }
    }

    /// Whether something was chosen or typed here that `cfg` does not have, because the
    /// connection is not filled in yet.
    pub fn is_unfinished(&self, cfg: &AppConfig) -> bool {
        self.problem().is_some() && !self.same_values(&Self::from_config(self.kind, cfg))
    }

    /// The stored settings changed from `before` to `now`, whether by this form or by somebody
    /// else. What was not changed here follows them; what is typed and not stored stays.
    pub fn follow(&mut self, before: &AppConfig, now: &AppConfig) {
        let before = Self::from_config(self.kind, before);
        let now = Self::from_config(self.kind, now);
        if self.method == before.method {
            self.method = now.method;
        }
        for field in SetupField::TEXT_FIELDS {
            if self.value(field).trim() == before.value(field).trim() {
                self.put(field, now.value(field));
            }
        }
        if !is_same_server(&self.token_of, &now.token_of) {
            self.mcp_token = now.mcp_token;
        }
        self.token_of = now.token_of;
        self.server_name = now.server_name;
        self.original_entry = now.original_entry;
    }

    /// Resolution status of a secret reference field.
    pub fn secret_status(&self, field: SetupField) -> SecretStatus {
        let value = self.value(field).trim();
        secret_spec_status((!value.is_empty()).then_some(value))
    }

    /// Whether the MCP server value is a URL (Streamable HTTP) rather than a command (stdio).
    pub fn mcp_is_url(&self) -> bool {
        let value = self.mcp_server.trim_start();
        value.starts_with("http://") || value.starts_with("https://")
    }

    /// The `[mcp_servers]` entry the selected method needs, or `None` when the method does not
    /// use MCP or the server is still empty.
    fn mcp_entry(&self) -> Option<McpServerConfig> {
        if self.method != ConnectionMethod::Mcp {
            return None;
        }
        let stored = self.stored_as(&self.mcp_server);
        if self.mcp_is_url() {
            return Some(McpServerConfig::StreamableHttp {
                url: self.mcp_server.trim().to_string(),
                bearer_token_env: non_empty(&self.mcp_token),
                headers: match stored {
                    Some(McpServerConfig::StreamableHttp { headers, .. }) => headers.clone(),
                    _ => BTreeMap::new(),
                },
            });
        }
        let mut parts = split_command_line(&self.mcp_server).into_iter();
        let command = parts.next()?;
        Some(McpServerConfig::Stdio {
            command,
            args: parts.collect(),
            env: match stored {
                Some(McpServerConfig::Stdio { env, .. }) => env.clone(),
                _ => BTreeMap::new(),
            },
        })
    }

    /// Writes the form into `cfg`. A form that still matches `cfg` leaves it untouched, so
    /// opening and saving Settings never rewrites provider config the user did not change.
    pub fn apply(&self, cfg: &mut AppConfig) {
        let current = Self::from_config(self.kind, cfg);
        if self.same_values(&current) {
            return;
        }

        match self.mcp_entry() {
            Some(entry) => {
                cfg.mcp_servers.insert(self.server_name.clone(), entry);
            }
            // Not using MCP (or not filled in yet): leave the server entry as it was on disk.
            None => match &self.original_entry {
                Some(entry) => {
                    cfg.mcp_servers
                        .insert(self.server_name.clone(), entry.clone());
                }
                None => {
                    cfg.mcp_servers.remove(&self.server_name);
                }
            },
        }

        match self.kind {
            ProviderKind::GitHub => {
                cfg.github.backend = if self.method == ConnectionMethod::Mcp {
                    GitHubBackend::Mcp
                } else {
                    GitHubBackend::GhCliOrRest
                };
                cfg.github.host = non_empty(&self.host);
                cfg.github.token_env = non_empty(&self.token);
            }
            ProviderKind::Atlassian => {
                cfg.atlassian.backend = if self.method == ConnectionMethod::Mcp {
                    AtlassianBackend::Mcp
                } else {
                    AtlassianBackend::Rest
                };
                cfg.atlassian.base_url = if self.method == ConnectionMethod::Off {
                    None
                } else {
                    non_empty(&self.base_url)
                };
                cfg.atlassian.email = non_empty(&self.email);
                cfg.atlassian.token_env = non_empty(&self.token);
            }
        }
    }

    /// Compares everything the user can edit, ignoring values of fields the selected method
    /// does not show.
    fn same_values(&self, other: &Self) -> bool {
        self.method == other.method
            && self
                .visible_fields()
                .into_iter()
                .all(|f| self.value(f).trim() == other.value(f).trim())
    }
}

/// Setup forms for every provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderSetups {
    pub github: ProviderSetup,
    pub atlassian: ProviderSetup,
}

impl ProviderSetups {
    pub fn from_config(cfg: &AppConfig) -> Self {
        Self {
            github: ProviderSetup::from_config(ProviderKind::GitHub, cfg),
            atlassian: ProviderSetup::from_config(ProviderKind::Atlassian, cfg),
        }
    }

    pub fn get(&self, kind: ProviderKind) -> &ProviderSetup {
        match kind {
            ProviderKind::GitHub => &self.github,
            ProviderKind::Atlassian => &self.atlassian,
        }
    }

    pub fn get_mut(&mut self, kind: ProviderKind) -> &mut ProviderSetup {
        match kind {
            ProviderKind::GitHub => &mut self.github,
            ProviderKind::Atlassian => &mut self.atlassian,
        }
    }

    /// Every visible row across all providers, in display order.
    pub fn rows(&self) -> Vec<(ProviderKind, SetupField)> {
        ProviderKind::ALL
            .into_iter()
            .flat_map(|kind| {
                self.get(kind)
                    .visible_fields()
                    .into_iter()
                    .map(move |field| (kind, field))
            })
            .collect()
    }

    pub fn apply(&self, cfg: &mut AppConfig) {
        for kind in ProviderKind::ALL {
            self.get(kind).apply(cfg);
        }
    }

    /// Whether a connection is chosen or typed that is not filled in yet
    /// ([`ProviderSetup::is_unfinished`]).
    pub fn is_unfinished(&self, cfg: &AppConfig) -> bool {
        ProviderKind::ALL
            .into_iter()
            .any(|kind| self.get(kind).is_unfinished(cfg))
    }

    /// [`ProviderSetup::follow`] for every form.
    pub fn follow(&mut self, before: &AppConfig, now: &AppConfig) {
        for kind in ProviderKind::ALL {
            self.get_mut(kind).follow(before, now);
        }
    }
}

impl Default for ProviderSetups {
    fn default() -> Self {
        Self::from_config(&AppConfig::default())
    }
}

/// The address of a hosted server, as the client that connects to it reads it.
fn server_address(server: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(server.trim()).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

/// The host of an address, with its port when it names one.
fn server_host(server: &str) -> Option<String> {
    let url = server_address(server)?;
    let port = url.port().map(|port| format!(":{port}"));
    Some(format!("{}{}", url.host_str()?, port.unwrap_or_default()))
}

/// A server as its field shows it.
fn server_line(entry: &McpServerConfig) -> String {
    match entry {
        McpServerConfig::Stdio { command, args, .. } => join_command_line(command, args),
        McpServerConfig::StreamableHttp { url, .. } => url.clone(),
    }
}

/// Whether what `a` is given can be given to `b`: an address with the same scheme, host and
/// port, or the same program, whatever its other arguments are.
fn is_same_server(a: &str, b: &str) -> bool {
    match (server_address(a), server_address(b)) {
        (Some(a), Some(b)) => a.origin() == b.origin(),
        (None, None) => split_command_line(a).first() == split_command_line(b).first(),
        _ => false,
    }
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Splits a command line into words, honouring single and double quotes.
pub fn split_command_line(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    for ch in line.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                in_word = true;
            }
            None if ch.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            None => {
                current.push(ch);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(current);
    }
    words
}

/// Inverse of [`split_command_line`]: quotes words that contain whitespace or quotes.
pub fn join_command_line(command: &str, args: &[String]) -> String {
    std::iter::once(command)
        .chain(args.iter().map(String::as_str))
        .map(|word| {
            if word.is_empty() {
                "\"\"".to_string()
            } else if !word.contains(|c: char| c.is_whitespace() || c == '"' || c == '\'') {
                word.to_string()
            } else if !word.contains('"') {
                format!("\"{word}\"")
            } else {
                format!("'{word}'")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_gh_cli_and_atlassian_off_and_applies_without_changes() {
        let cfg = AppConfig::default();
        let setups = ProviderSetups::from_config(&cfg);
        assert_eq!(setups.github.method, ConnectionMethod::GhCli);
        assert_eq!(setups.atlassian.method, ConnectionMethod::Off);
        assert_eq!(
            setups.rows(),
            vec![
                (ProviderKind::GitHub, SetupField::Method),
                (ProviderKind::GitHub, SetupField::GitHubHost),
                (ProviderKind::GitHub, SetupField::Token),
                (ProviderKind::Atlassian, SetupField::Method),
            ]
        );

        let mut applied = cfg.clone();
        setups.apply(&mut applied);
        assert_eq!(applied, cfg);
    }

    #[test]
    fn mcp_command_becomes_a_stdio_server_entry() {
        let mut cfg = AppConfig::default();
        let mut setup = ProviderSetup::from_config(ProviderKind::Atlassian, &cfg);
        setup.method = ConnectionMethod::Mcp;
        assert_eq!(
            setup.visible_fields(),
            vec![SetupField::Method, SetupField::McpServer]
        );
        assert_eq!(
            setup.problem(),
            Some("Enter a command or URL to finish setup.")
        );

        // Nothing is written until the server is filled in.
        setup.apply(&mut cfg);
        assert!(cfg.mcp_servers.is_empty());
        assert_eq!(cfg.validate(None), Vec::new());

        setup.set_value(
            SetupField::McpServer,
            "docker mcp gateway run --servers atlassian",
        );
        assert_eq!(setup.problem(), None);
        setup.apply(&mut cfg);

        assert_eq!(cfg.atlassian.backend, AtlassianBackend::Mcp);
        assert_eq!(cfg.atlassian.base_url, None);
        assert_eq!(
            cfg.mcp_servers.get("atlassian"),
            Some(&McpServerConfig::Stdio {
                command: "docker".to_string(),
                args: ["mcp", "gateway", "run", "--servers", "atlassian"]
                    .map(String::from)
                    .to_vec(),
                env: BTreeMap::new(),
            })
        );
        assert!(
            crate::providers::build_atlassian_provider(
                &cfg,
                std::path::Path::new("/acme/platform")
            )
            .unwrap()
            .is_some()
        );
        assert_eq!(cfg.validate(None), Vec::new());

        // Reloading the saved config shows the same choice and command.
        let reloaded = ProviderSetup::from_config(ProviderKind::Atlassian, &cfg);
        assert_eq!(reloaded.method, ConnectionMethod::Mcp);
        assert_eq!(
            reloaded.mcp_server,
            "docker mcp gateway run --servers atlassian"
        );
    }

    #[test]
    fn mcp_url_becomes_an_http_entry_and_edits_keep_args_env_and_headers() {
        let mut cfg = AppConfig::default();
        cfg.github.backend = GitHubBackend::Mcp;
        cfg.mcp_servers.insert(
            "github".to_string(),
            McpServerConfig::Stdio {
                command: "github-mcp-server".to_string(),
                args: vec!["stdio".to_string(), "--toolsets=pull requests".to_string()],
                env: BTreeMap::from([("GITHUB_HOST".to_string(), "ghe.local".to_string())]),
            },
        );
        let original = cfg.clone();

        let mut setup = ProviderSetup::from_config(ProviderKind::GitHub, &cfg);
        assert_eq!(setup.method, ConnectionMethod::Mcp);
        let command = "github-mcp-server stdio \"--toolsets=pull requests\"";
        assert_eq!(setup.mcp_server, command);

        // A URL switches the entry to Streamable HTTP and reveals the bearer token field.
        setup.set_value(
            SetupField::McpServer,
            " https://api.githubcopilot.com/mcp/ ",
        );
        assert_eq!(
            setup.visible_fields(),
            vec![
                SetupField::Method,
                SetupField::McpServer,
                SetupField::McpToken
            ]
        );
        setup.set_value(SetupField::McpToken, "GITHUB_TOKEN");
        setup.apply(&mut cfg);
        assert_eq!(
            cfg.mcp_servers.get("github"),
            Some(&McpServerConfig::StreamableHttp {
                url: "https://api.githubcopilot.com/mcp/".to_string(),
                bearer_token_env: Some("GITHUB_TOKEN".to_string()),
                headers: BTreeMap::new(),
            })
        );

        // Back to the command: quoted arguments and env survive.
        setup.set_value(SetupField::McpServer, command);
        setup.apply(&mut cfg);
        assert_eq!(cfg, original);

        // gh CLI leaves the on-disk server entry alone.
        setup.method = ConnectionMethod::GhCli;
        setup.apply(&mut cfg);
        assert_eq!(cfg.github.backend, GitHubBackend::GhCliOrRest);
        assert_eq!(cfg.mcp_servers, original.mcp_servers);
    }

    /// `edit` on the form of `kind`, stored at once, as the desktop app does.
    fn store(form: &mut ProviderSetup, cfg: &mut AppConfig, edit: impl FnOnce(&mut ProviderSetup)) {
        let before = cfg.clone();
        edit(form);
        form.apply(cfg);
        form.follow(&before, cfg);
    }

    fn hosted(url: &str, token: Option<&str>, header: Option<&str>) -> McpServerConfig {
        McpServerConfig::StreamableHttp {
            url: url.to_string(),
            bearer_token_env: token.map(str::to_string),
            headers: header
                .map(|value| ("X-Key".to_string(), value.to_string()))
                .into_iter()
                .collect(),
        }
    }

    fn with_server(server: McpServerConfig) -> (AppConfig, ProviderSetup) {
        let mut cfg = AppConfig::default();
        cfg.github.backend = GitHubBackend::Mcp;
        cfg.mcp_servers.insert("github".to_string(), server);
        let form = ProviderSetup::from_config(ProviderKind::GitHub, &cfg);
        (cfg, form)
    }

    fn command(command: &str, args: &[&str], env: &[(&str, &str)]) -> McpServerConfig {
        McpServerConfig::Stdio {
            command: command.to_string(),
            args: args.iter().map(ToString::to_string).collect(),
            env: env
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
        }
    }

    #[test]
    fn a_change_that_would_remove_a_login_says_so_for_an_address_and_for_a_command() {
        let address = "https://one.example.com:8443/mcp";
        let docker = || {
            command(
                "/opt/bin/docker",
                &["run", "github"],
                &[("TOKEN", "secret")],
            )
        };
        let of_docker = Some("The login stored for docker would be removed.");
        let of_one = Some("The login stored for one.example.com:8443 would be removed.");
        for (stored, typed, said) in [
            (
                hosted(address, Some("ONE"), None),
                "https://two.example.com",
                of_one,
            ),
            (hosted(address, None, Some("secret")), "my-server", of_one),
            (hosted(address, None, None), "https://two.example.com", None),
            (
                hosted(address, Some("ONE"), Some("secret")),
                "https://one.example.com:8443",
                None,
            ),
            (docker(), "https://two.example.com", of_docker),
            (docker(), "other-program run github", of_docker),
            (docker(), "docker run github", of_docker),
            // The same program with other arguments.
            (docker(), "/opt/bin/docker run --read-only github", None),
            (command("docker", &[], &[]), "https://two.example.com", None),
            // On the way to another text.
            (docker(), " ", None),
        ] {
            let (cfg, mut form) = with_server(stored.clone());
            assert_eq!(form.login_removed_by(typed).as_deref(), said, "{typed}");
            // The terminal app asks once it is typed, and until it is saved.
            form.set_value(SetupField::McpServer, typed);
            assert_eq!(form.login_removed_by(typed).as_deref(), said, "{typed}");
            assert!(!format!("{said:?}").contains("secret"));
            // Without the connection being used the server stays as it is, until it is used.
            form.method = ConnectionMethod::GhCli;
            assert_eq!(form.login_removed_by(typed).as_deref(), said, "{typed}");
            let mut now = cfg.clone();
            form.apply(&mut now);
            assert_eq!(now.mcp_servers["github"], stored);
        }
        let new = ProviderSetup::from_config(ProviderKind::GitHub, &AppConfig::default());
        assert_eq!(new.login_removed_by("my-server"), None);
    }

    #[test]
    fn the_environment_of_a_command_stays_with_its_program() {
        let env = [("TOKEN", "secret")];
        for (typed, stored) in [
            (
                "docker run --read-only",
                command("docker", &["run", "--read-only"], &env),
            ),
            ("docker", command("docker", &[], &env)),
            ("podman run", command("podman", &["run"], &[])),
            (
                "https://two.example.com",
                hosted("https://two.example.com", None, None),
            ),
        ] {
            let (mut cfg, mut form) = with_server(command("docker", &["run"], &env));
            store(&mut form, &mut cfg, |f| {
                f.set_value(SetupField::McpServer, typed)
            });
            assert_eq!(cfg.mcp_servers["github"], stored);
        }
    }

    #[test]
    fn a_login_does_not_go_along_to_another_address() {
        let old = "https://one.example.com/mcp";
        for new in [
            "http://one.example.com/mcp",
            "https://two.example.com/mcp",
            "https://one.example.com:8443/mcp",
            "https://one.example.com@two.example.com/mcp",
            "my-server stdio",
        ] {
            let (mut cfg, mut form) = with_server(hosted(old, Some("ONE"), Some("secret")));
            store(&mut form, &mut cfg, |f| {
                f.set_value(SetupField::McpServer, new);
            });
            let stored = format!("{:?}", cfg.mcp_servers["github"]);
            assert!(
                !stored.contains("ONE") && !stored.contains("secret"),
                "{stored}"
            );
            assert_eq!(form.mcp_token, "");

            // A token that is entered now is for the new address.
            if form.mcp_is_url() {
                store(&mut form, &mut cfg, |f| {
                    f.set_value(SetupField::McpToken, "TWO");
                });
                assert_eq!(cfg.mcp_servers["github"], hosted(new, Some("TWO"), None));
            }
        }
    }

    #[test]
    fn a_login_stays_with_its_address() {
        for new in [
            "https://one.example.com/other?x=1",
            "https://One.example.com:443/mcp",
        ] {
            let (mut cfg, mut form) = with_server(hosted(
                "https://one.example.com/mcp",
                Some("ONE"),
                Some("v"),
            ));
            store(&mut form, &mut cfg, |f| {
                f.set_value(SetupField::McpServer, new);
            });
            assert_eq!(
                cfg.mcp_servers["github"],
                hosted(new, Some("ONE"), Some("v"))
            );
        }
    }

    /// The terminal app stores nothing before Save: what was removed is still known then.
    #[test]
    fn the_login_is_back_with_the_address_that_is_stored() {
        let old = hosted("https://one.example.com/mcp", Some("ONE"), Some("v"));
        let (mut cfg, mut form) = with_server(old.clone());
        form.set_value(SetupField::McpServer, "https://two.example.com");
        form.set_value(SetupField::McpToken, "TWO");
        // An empty field is on the way to another text.
        form.set_value(SetupField::McpServer, "");
        assert_eq!(form.mcp_token, "TWO");
        form.set_value(SetupField::McpServer, "https://three.example.com");
        assert_eq!(form.mcp_token, "");
        form.set_value(SetupField::McpServer, "https://one.example.com/mcp");
        assert_eq!(form.mcp_token, "ONE");
        form.apply(&mut cfg);
        assert_eq!(cfg.mcp_servers["github"], old);
    }

    /// Another app moved the server while its address was being typed anew.
    #[test]
    fn a_form_that_follows_takes_the_login_of_the_address_it_takes() {
        let (before, mut form) =
            with_server(hosted("https://one.example.com", Some("ONE"), Some("v")));
        let (now, theirs) = with_server(hosted("https://two.example.com", Some("TWO"), None));
        let mut typed = form.clone();
        form.follow(&before, &now);
        assert_eq!(form, theirs);
        typed.set_value(SetupField::McpServer, "");
        typed.set_value(SetupField::McpToken, "MINE");
        typed.follow(&before, &now);
        assert_eq!(typed.mcp_token, "TWO");
    }

    #[test]
    fn a_server_that_was_stored_stays_when_another_connection_is_chosen() {
        for old in [None, Some("old-server --a")] {
            let mut cfg = AppConfig::default();
            let mut form = ProviderSetup::from_config(ProviderKind::GitHub, &cfg);
            if let Some(old) = old {
                form.method = ConnectionMethod::Mcp;
                store(&mut form, &mut cfg, |f| {
                    f.set_value(SetupField::McpServer, old)
                });
            } else {
                form.method = ConnectionMethod::Mcp;
            }
            store(&mut form, &mut cfg, |f| {
                f.set_value(SetupField::McpServer, "new-server");
            });
            let stored = cfg.mcp_servers.clone();
            store(&mut form, &mut cfg, |f| f.method = ConnectionMethod::GhCli);
            assert_eq!(cfg.github.backend, GitHubBackend::GhCliOrRest);
            assert_eq!(cfg.mcp_servers, stored, "{old:?}");
            store(&mut form, &mut cfg, |f| f.method = ConnectionMethod::Mcp);
            assert_eq!(cfg.mcp_servers, stored, "{old:?}");
        }
    }

    #[test]
    fn a_form_follows_what_somebody_else_stored_and_keeps_what_is_typed() {
        let before = AppConfig::default();
        let mut form = ProviderSetup::from_config(ProviderKind::Atlassian, &before);
        assert!(!form.is_unfinished(&before));
        form.method = ConnectionMethod::JiraRest;
        form.set_value(SetupField::Email, "dev@example.com");
        assert!(form.is_unfinished(&before));

        let mut now = before.clone();
        now.atlassian.token_env = Some("THEIR_TOKEN".to_string());
        now.mcp_servers.insert(
            "atlassian".to_string(),
            McpServerConfig::Stdio {
                command: "their-server".to_string(),
                args: Vec::new(),
                env: BTreeMap::from([("K".to_string(), "v".to_string())]),
            },
        );
        form.follow(&before, &now);
        assert_eq!(form.method, ConnectionMethod::JiraRest);
        assert_eq!(form.email, "dev@example.com");
        assert_eq!(form.token, "THEIR_TOKEN");
        assert!(form.is_unfinished(&now));

        // Finished, it leaves what they stored as it is.
        let mut stored = now.clone();
        store(&mut form, &mut stored, |f| {
            f.set_value(SetupField::BaseUrl, "https://acme.atlassian.net");
        });
        assert!(!form.is_unfinished(&stored));
        assert_eq!(stored.mcp_servers, now.mcp_servers);
        assert_eq!(stored.atlassian.token_env, now.atlassian.token_env);

        // With nothing typed it is what is stored.
        let mut plain = ProviderSetup::from_config(ProviderKind::Atlassian, &before);
        plain.follow(&before, &stored);
        assert_eq!(
            plain,
            ProviderSetup::from_config(ProviderKind::Atlassian, &stored)
        );
    }

    #[test]
    fn atlassian_rest_and_off_map_to_config() {
        let mut cfg = AppConfig::default();
        let mut setup = ProviderSetup::from_config(ProviderKind::Atlassian, &cfg);
        setup.method = ConnectionMethod::JiraRest;
        assert_eq!(
            setup.problem(),
            Some("Enter your Jira base URL to finish setup.")
        );
        setup.set_value(SetupField::BaseUrl, "https://acme.atlassian.net");
        setup.set_value(SetupField::Email, "dev@example.com");
        setup.set_value(SetupField::Token, "JIRA_API_TOKEN");
        setup.apply(&mut cfg);
        assert_eq!(cfg.atlassian.backend, AtlassianBackend::Rest);
        assert_eq!(
            cfg.atlassian.base_url.as_deref(),
            Some("https://acme.atlassian.net")
        );
        assert_eq!(
            ProviderSetup::from_config(ProviderKind::Atlassian, &cfg).method,
            ConnectionMethod::JiraRest
        );

        setup.method = ConnectionMethod::Off;
        setup.apply(&mut cfg);
        assert!(
            crate::providers::build_atlassian_provider(
                &cfg,
                std::path::Path::new("/acme/platform")
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(
            ProviderSetup::from_config(ProviderKind::Atlassian, &cfg).method,
            ConnectionMethod::Off
        );
    }

    #[test]
    fn command_lines_round_trip_through_split_and_join() {
        let words = split_command_line("npx -y \"my server\" 'it said \"hi\"'  --flag");
        assert_eq!(
            words,
            ["npx", "-y", "my server", "it said \"hi\"", "--flag"]
        );
        let joined = join_command_line(&words[0], &words[1..]);
        assert_eq!(split_command_line(&joined), words);
    }
}
