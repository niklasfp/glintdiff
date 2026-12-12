//! What opencode is started with, so that its session holds only the rules GlintDiff gives it.
//!
//! opencode reads its configuration from several places and merges them: the reviewer's global
//! file, files named by variables, the inline configuration in `OPENCODE_CONFIG_CONTENT` (where
//! GlintDiff puts its own), and a managed configuration of the machine. A permission block is a
//! list of rules in the order their keys are written, the last rule that matches a tool wins,
//! and a merge keeps the order of keys that were already there. So GlintDiff's `"*": "deny"`,
//! written over a built-in agent the reviewer has rules for (`agent.build.permission`), lands
//! before the reviewer's own rules, and a rule of theirs that allows the shell, edits, the web
//! or sub-agents wins.
//!
//! Hence the session runs in an agent of GlintDiff's own ([`OwnedAgent`]): defined only in
//! GlintDiff's inline configuration, under a name made new for every launch, so no other
//! configuration can have rules for it. Its block starts with `"*": "deny"`. In Ask it holds no
//! rule that asks, so no permission request arises that anything (a client, a plugin) could
//! answer; in Code Mode the rules for edits, commands and fetches ask, and the reviewer answers
//! in GlintDiff.
//! GlintDiff's MCP server is handed over under a name made new for every launch as well
//! ([`OwnedAgent::server`]), so no server of the reviewer's gives a tool the name of one the
//! block allows. The caller selects the agent for the session and refuses the question when
//! opencode does not offer it ([`not_offered`]).
//!
//! What this does not reach: a managed configuration of the machine (it is merged after
//! GlintDiff's), and plugins the reviewer installed, which opencode loads and runs as the
//! reviewer's own code and which can change the configuration it reads; opencode has no
//! switch that leaves them out.
//!
//! Only opencode [`MIN_VERSION`] and later is started for a question: [`check_version`] reads
//! the version opencode reports in the ACP handshake.

use std::process::Command;

use agent_client_protocol::v1::schema::Implementation;
use serde_json::{Map, Value, json};

use super::private_dir::random_name;

/// File names under which opencode is installed.
pub(crate) const PROGRAMS: &[&str] = &["opencode", "opencode-ai"];

/// Variables of the reviewer's environment that are taken out of opencode's.
///
/// `OPENCODE_PERMISSION` (a permission block merged after the inline configuration),
/// `OPENCODE_CONFIG` and `OPENCODE_CONFIG_DIR` (another configuration file or directory, with
/// agents and plugins of its own) and `OPENCODE_AUTO_SHARE` (every session shared) would undo
/// what GlintDiff sets; not every version reads all of them. `OPENCODE_CONFIG_PROJECT_DISABLE`
/// is read before `OPENCODE_DISABLE_PROJECT_CONFIG` (opencode 2.4.3), so a value of the
/// reviewer's there would let the project files of a directory above the session back in.
///
/// `OPENCODE_FLAGS` turns experimental features on, and `OPENCODE_TEST_HOME` takes the home
/// directory, and with it the global configuration, from elsewhere.
/// `OPENCODE_CLI_CONFIG_CONTENT` is configuration of yet another source.
pub(crate) const OVERRIDING_VARIABLES: &[&str] = &[
    "OPENCODE_PERMISSION",
    "OPENCODE_CONFIG",
    "OPENCODE_CONFIG_DIR",
    "OPENCODE_AUTO_SHARE",
    "OPENCODE_CONFIG_PROJECT_DISABLE",
    "OPENCODE_FLAGS",
    "OPENCODE_TEST_HOME",
    "OPENCODE_CLI_CONFIG_CONTENT",
];

/// The variable opencode reads its inline configuration from.
pub(crate) const CONFIG_CONTENT: &str = "OPENCODE_CONFIG_CONTENT";

/// The variable that keeps opencode from the project files of every directory from its own up
/// to the root of the file system. The private directory alone does not: opencode looks past
/// the empty repository there.
pub(crate) const DISABLE_PROJECT_CONFIG: &str = "OPENCODE_DISABLE_PROJECT_CONFIG";

/// The variable that keeps opencode from Claude Code's instructions and skills (`CLAUDE.md`,
/// `~/.claude/skills`), which it otherwise reads.
pub(crate) const DISABLE_CLAUDE_CODE: &str = "OPENCODE_DISABLE_CLAUDE_CODE";

/// The oldest opencode GlintDiff starts for a session, as (major, minor, patch).
///
/// 2.0.30 is the first version that reads [`DISABLE_CLAUDE_CODE`]: older ones read Claude
/// Code's instructions and skills from the home directory, and nothing can keep them from it.
/// It also has every other switch GlintDiff sets and answers a call of a tool the agent does
/// not have with the sentence GlintDiff recognises.
pub(crate) const MIN_VERSION: (u64, u64, u64) = (2, 0, 30);

/// The longest version text a refusal repeats; the rest of what an agent sent is left out.
const MAX_SHOWN_VERSION_CHARS: usize = 40;

/// Whether the agent that answered the ACP handshake with `agent_info` is an opencode
/// GlintDiff starts sessions with: [`MIN_VERSION`] or later. The caller has already decided
/// the agent is opencode, so a missing or unreadable version is refused too. The error is the
/// sentence the reviewer is told, complete on its own.
pub(crate) fn check_version(agent_info: Option<&Implementation>) -> Result<(), String> {
    let (major, minor, patch) = MIN_VERSION;
    let needed = format!(
        "GlintDiff needs opencode {major}.{minor}.{patch} or later. Update opencode, then try \
         again."
    );
    let reported = agent_info
        .map(|info| info.version.trim())
        .filter(|version| !version.is_empty());
    let Some(reported) = reported else {
        return Err(format!(
            "opencode did not say which version it is, so no session was started and the \
             question was not sent. {needed}"
        ));
    };
    let shown: String = reported
        .chars()
        .take(MAX_SHOWN_VERSION_CHARS)
        .flat_map(char::escape_default)
        .collect();
    // A command taken for opencode can start something else; name what answered.
    let who = agent_info
        .map(|info| info.title.as_deref().unwrap_or(&info.name).trim())
        .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case("opencode"))
        .map(|name| {
            name.chars()
                .take(MAX_SHOWN_VERSION_CHARS)
                .flat_map(char::escape_default)
                .collect::<String>()
        })
        .unwrap_or_else(|| "opencode".to_string());
    match parse_version(reported) {
        Some(version) if version >= (major, minor, patch, true) => Ok(()),
        Some(_) => Err(format!(
            "This is {who} {shown}, so no session was started and the question was not \
             sent. {needed}"
        )),
        None => Err(format!(
            "opencode gave its version as \"{shown}\", which GlintDiff cannot read, so no \
             session was started and the question was not sent. {needed}"
        )),
    }
}

/// `major.minor.patch` with an optional `v` before it and an optional `-pre-release` or
/// `+build` after it, as (major, minor, patch, released): a pre-release comes before the
/// release of the same number. Anything else is unreadable.
fn parse_version(text: &str) -> Option<(u64, u64, u64, bool)> {
    let text = text.strip_prefix('v').unwrap_or(text);
    let (core, released) = match text.find(['-', '+']) {
        Some(cut) => (&text[..cut], text[cut..].starts_with('+')),
        None => (text, true),
    };
    let mut parts = core.split('.').map(|part| {
        (!part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse::<u64>().ok())
            .flatten()
    });
    let version = (parts.next()??, parts.next()??, parts.next()??, released);
    parts.next().is_none().then_some(version)
}

/// opencode's built-in agents that take part in a session, which get the session's block too.
const BUILT_IN_AGENTS: &[&str] = &["build", "plan", "general", "explore"];

/// opencode's hidden agents (titles, summaries, compaction), which need no tool.
const HIDDEN_AGENTS: &[&str] = &["compaction", "title", "summary"];

/// An agent defined only in the configuration GlintDiff hands opencode, under a name no other
/// configuration can know: a prefix of the caller's and 64 random bits, new for every launch.
///
/// GlintDiff's MCP server gets such a name too ([`OwnedAgent::server`]). opencode names an MCP
/// tool `<server>_<tool>`, every character other than a letter, digit, `_` or `-` made `_`, and
/// keeps one tool per name: a server of the reviewer's called `glintdiff_get` (or
/// `glintdiff.get`) with a tool `file_diff` would otherwise give `glintdiff_get_file_diff`, a
/// name the agent's block allows and a call that reads as GlintDiff's own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnedAgent {
    name: String,
    server: String,
}

impl OwnedAgent {
    /// A new agent whose name starts with `prefix` (`glintdiff-ask` gives
    /// `glintdiff-ask-3f09c1d2a4b5e6f7`), and a new name for GlintDiff's MCP server
    /// (`glintdiff-9a0b1c2d3e4f5a6b`).
    pub(crate) fn new(prefix: &str) -> Self {
        Self {
            name: format!("{prefix}-{}", &random_name()[..16]),
            server: format!("glintdiff-{}", &random_name()[..16]),
        }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// The name GlintDiff's MCP server is handed to opencode under, made only of characters
    /// opencode keeps in a tool's name.
    pub(crate) fn server(&self) -> &str {
        &self.server
    }

    /// The tool of [`OwnedAgent::server`] that `label`, a call's name or title as opencode
    /// gives it (`<server>_<tool>`), is a call of, if it is one and nothing else.
    pub(crate) fn server_tool<'a>(&self, label: &'a str) -> Option<&'a str> {
        label
            .strip_prefix(self.server.as_str())?
            .strip_prefix('_')
            .filter(|tool| !tool.is_empty())
    }
}

/// A permission block that allows the tools of `server` named in `tools` and nothing else:
/// `"*": "deny"` first, sub-agents (`task`) denied by name, and every allowed tool named in
/// full, so a server whose name only starts with `server` gains nothing.
pub(crate) fn only_tools_of(server: &str, tools: &[&str]) -> Value {
    let mut block = Map::new();
    block.insert("*".to_string(), json!("deny"));
    block.insert("task".to_string(), json!("deny"));
    for tool in tools {
        block.insert(format!("{server}_{tool}"), json!("allow"));
    }
    Value::Object(block)
}

/// The inline configuration opencode is started with.
///
/// It starts from the reviewer's own inline configuration (`reviewer`), whose other settings
/// (a model, a provider) are kept. Their deprecated `permissions`, `tools` and `agents` are
/// removed, and every agent they configure gets `permission` and nothing that overrides it.
/// The built-in agents get `permission` as well and the hidden ones a block that denies
/// everything, which does not make them safe to use when the reviewer has rules for them
/// elsewhere, but does no harm. Then `agent` is added under its name with `permission`, made
/// the default agent, sharing is switched off, and so are language servers and formatters.
pub(crate) fn config_content(
    reviewer: Option<&str>,
    agent: &OwnedAgent,
    description: &str,
    permission: &Value,
) -> String {
    let mut config = reviewer
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default();
    for key in [
        "permissions",
        "tools",
        "agents",
        "autoshare",
        "share",
        "default_agent",
    ] {
        config.remove(key);
    }
    for section in ["agent", "mode"] {
        if let Some(Value::Object(agents)) = config.get_mut(section) {
            for entry in agents.values_mut() {
                restrict(entry, permission);
            }
        }
    }
    let agents = match config.entry("agent") {
        serde_json::map::Entry::Occupied(entry) => entry.into_mut(),
        serde_json::map::Entry::Vacant(entry) => entry.insert(json!({})),
    };
    if !agents.is_object() {
        *agents = json!({});
    }
    let Value::Object(agents) = agents else {
        unreachable!("replaced by an object above");
    };
    for name in BUILT_IN_AGENTS {
        restrict(agents.entry(*name).or_insert_with(|| json!({})), permission);
    }
    for name in HIDDEN_AGENTS {
        restrict(
            agents.entry(*name).or_insert_with(|| json!({})),
            &json!({ "*": "deny" }),
        );
    }
    agents.insert(
        agent.name.clone(),
        json!({
            "mode": "primary",
            "description": description,
            "permission": permission,
        }),
    );
    config.insert("permission".to_string(), permission.clone());
    config.insert("default_agent".to_string(), json!(agent.name));
    config.insert("share".to_string(), json!("disabled"));
    config.insert("lsp".to_string(), json!(false));
    config.insert("formatter".to_string(), json!(false));
    Value::Object(config).to_string()
}

/// Gives an agent entry `permission` and takes out what could override it.
fn restrict(entry: &mut Value, permission: &Value) {
    if !entry.is_object() {
        *entry = json!({});
    }
    if let Value::Object(entry) = entry {
        entry.remove("permissions");
        entry.remove("tools");
        entry.insert("permission".to_string(), permission.clone());
    }
}

/// The variables opencode is started with: the inline configuration of [`config_content`],
/// built on the one in the reviewer's environment, read through `env`, and the switch that
/// keeps it from project files.
pub(crate) fn environment(
    env: impl Fn(&str) -> Option<String>,
    agent: &OwnedAgent,
    description: &str,
    permission: &Value,
) -> Vec<(String, String)> {
    let reviewer = env(CONFIG_CONTENT);
    vec![
        (
            CONFIG_CONTENT.to_string(),
            config_content(reviewer.as_deref(), agent, description, permission),
        ),
        (DISABLE_PROJECT_CONFIG.to_string(), "1".to_string()),
        (DISABLE_CLAUDE_CODE.to_string(), "1".to_string()),
    ]
}

/// Takes [`OVERRIDING_VARIABLES`] out of the environment `command` starts with.
pub(crate) fn remove_overrides(command: &mut Command) {
    for variable in OVERRIDING_VARIABLES {
        command.env_remove(variable);
    }
}

/// What the reviewer is told when opencode does not offer the agent GlintDiff defined for the
/// session, or does not take it: the session was started, but the question was not sent.
pub(crate) fn not_offered(detail: &str) -> String {
    format!(
        "opencode did not take GlintDiff's own agent for this session ({detail}), so the \
         question was not sent. Without that agent, opencode's own agents run with your opencode \
         permission rules, which may allow commands and edits. Update opencode, or pick \
         another agent under Settings → Assistant."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block() -> Value {
        only_tools_of("glintdiff", &["get_file_diff", "get_review_summary"])
    }

    #[test]
    fn the_block_denies_everything_first_and_names_each_allowed_tool() {
        let block = block();
        let keys: Vec<&str> = block
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "*",
                "task",
                "glintdiff_get_file_diff",
                "glintdiff_get_review_summary"
            ]
        );
        assert_eq!(block["*"], "deny");
        assert_eq!(block["task"], "deny");
        assert!(
            block
                .as_object()
                .unwrap()
                .values()
                .all(|rule| rule == "deny" || rule == "allow"),
            "no rule asks: {block}"
        );
    }

    #[test]
    fn owned_agents_get_a_new_unguessable_name_every_time() {
        let names: std::collections::HashSet<String> = (0..32)
            .map(|_| OwnedAgent::new("glintdiff-ask").name().to_string())
            .collect();
        assert_eq!(names.len(), 32);
        for name in &names {
            let random = name.strip_prefix("glintdiff-ask-").unwrap();
            assert_eq!(random.len(), 16, "{name}");
            assert!(random.chars().all(|c| c.is_ascii_hexdigit()), "{name}");
        }
    }

    #[test]
    fn the_mcp_server_gets_a_new_name_that_opencode_keeps_as_it_is() {
        let agents: Vec<OwnedAgent> = (0..32).map(|_| OwnedAgent::new("glintdiff-ask")).collect();
        let servers: std::collections::HashSet<&str> =
            agents.iter().map(OwnedAgent::server).collect();
        assert_eq!(servers.len(), 32);
        for agent in &agents {
            let server = agent.server();
            let random = server.strip_prefix("glintdiff-").unwrap();
            assert_eq!(random.len(), 16, "{server}");
            assert!(random.chars().all(|c| c.is_ascii_hexdigit()), "{server}");
            assert_ne!(server, agent.name());
        }

        let agent = &agents[0];
        let server = agent.server();
        assert_eq!(
            agent.server_tool(&format!("{server}_read_file")),
            Some("read_file")
        );
        for label in [
            "glintdiff_read_file".to_string(),
            "glintdiff-read_file".to_string(),
            format!("{server}_"),
            format!("{server}read_file"),
            format!("x{server}_read_file"),
            format!("{}_read_file", agents[1].server()),
            server.to_string(),
        ] {
            assert_eq!(agent.server_tool(&label), None, "{label}");
        }
    }

    #[test]
    fn the_config_defines_the_owned_agent_and_makes_it_the_default() {
        let agent = OwnedAgent::new("glintdiff-ask");
        let config: Value =
            serde_json::from_str(&config_content(None, &agent, "Review", &block())).unwrap();
        let owned = &config["agent"][agent.name()];
        assert_eq!(owned["mode"], "primary");
        assert_eq!(owned["description"], "Review");
        assert_eq!(owned["permission"], block());
        assert_eq!(
            owned["permission"]
                .as_object()
                .unwrap()
                .keys()
                .next()
                .unwrap(),
            "*"
        );
        assert_eq!(config["default_agent"], agent.name());
        assert_eq!(config["share"], "disabled");
        assert_eq!(config["permission"], block());
        assert_eq!(config["lsp"], false);
        assert_eq!(config["formatter"], false);
        for name in BUILT_IN_AGENTS {
            assert_eq!(config["agent"][name]["permission"], block(), "{name}");
        }
        for name in HIDDEN_AGENTS {
            assert_eq!(
                config["agent"][name]["permission"],
                json!({"*": "deny"}),
                "{name}"
            );
        }
    }

    #[test]
    fn the_reviewers_inline_config_keeps_its_settings_but_not_its_permissions() {
        let agent = OwnedAgent::new("glintdiff-ask");
        let reviewer = json!({
            "model": "x/y",
            "provider": {"local": {"options": {"baseURL": "http://127.0.0.1:1"}}},
            "permission": {"bash": "allow"},
            "permissions": {"bash": "allow"},
            "tools": {"bash": true},
            "agents": {"mine": {"permission": {"*": "allow"}}},
            "share": "auto",
            "autoshare": true,
            "default_agent": "build",
            "agent": {
                "build": {"permission": {"*": "ask", "bash": "allow"}, "tools": {"bash": true}},
                "mine": {"permission": {"edit": "allow"}, "permissions": {"edit": "allow"}},
                "broken": "not an object",
            },
            "mode": {"build": {"permission": {"bash": "allow"}}},
        })
        .to_string();
        let config: Value =
            serde_json::from_str(&config_content(Some(&reviewer), &agent, "Review", &block()))
                .unwrap();
        assert_eq!(config["model"], "x/y");
        assert_eq!(
            config["provider"]["local"]["options"]["baseURL"],
            "http://127.0.0.1:1"
        );
        assert_eq!(config["permission"], block());
        for gone in ["permissions", "tools", "agents", "autoshare"] {
            assert_eq!(config[gone], Value::Null, "{gone}");
        }
        assert_eq!(config["share"], "disabled");
        assert_eq!(config["default_agent"], agent.name());
        for name in ["build", "mine", "broken"] {
            let entry = &config["agent"][name];
            assert_eq!(entry["permission"], block(), "{name}");
            assert_eq!(entry["tools"], Value::Null, "{name}");
            assert_eq!(entry["permissions"], Value::Null, "{name}");
        }
        assert_eq!(config["mode"]["build"]["permission"], block());

        // A value that is not a JSON object is replaced; so is an `agent` that is not one.
        for reviewer in ["not json", "[1, 2]", r#"{"agent": 3}"#] {
            let config: Value =
                serde_json::from_str(&config_content(Some(reviewer), &agent, "Review", &block()))
                    .unwrap();
            assert_eq!(config["agent"][agent.name()]["permission"], block());
            assert_eq!(config["default_agent"], agent.name());
        }
    }

    fn info(version: &str) -> Implementation {
        Implementation::new("OpenCode", version)
    }

    #[test]
    fn opencode_older_than_the_floor_is_refused() {
        for version in [
            "1.18.31",
            "1.19.6",
            "2.0.0",
            "2.0.29",
            "2.0.30-beta.1",
            "0.0.0-dev-1234",
        ] {
            let message = check_version(Some(&info(version))).unwrap_err();
            assert!(
                message.contains(&format!("This is opencode {version}")),
                "{message}"
            );
            assert!(
                message.contains("GlintDiff needs opencode 2.0.30 or later"),
                "{message}"
            );
            assert!(
                message.contains("so no session was started and the question was not sent"),
                "{message}"
            );
        }
    }

    #[test]
    fn an_agent_that_is_not_opencode_is_named_in_the_refusal() {
        let message = check_version(Some(&Implementation::new("gemini", "0.9.1"))).unwrap_err();
        assert!(message.contains("This is gemini 0.9.1"), "{message}");
        let titled = Implementation::new("opencode", "1.18.31").title("OpenCode".to_string());
        let message = check_version(Some(&titled)).unwrap_err();
        assert!(message.contains("This is opencode 1.18.31"), "{message}");
    }

    #[test]
    fn opencode_at_or_after_the_floor_is_allowed() {
        for version in [
            "2.0.30",
            "2.0.31",
            "2.1.0",
            "2.4.3",
            "v2.4.3",
            " 2.4.3 ",
            "2.1.0-beta.1",
            "2.4.3+build.7",
            "3.0.0",
            "10.0.0",
        ] {
            assert_eq!(check_version(Some(&info(version))), Ok(()), "{version}");
        }
    }

    #[test]
    fn opencode_that_does_not_say_its_version_or_says_it_unreadably_is_refused() {
        let missing = check_version(None).unwrap_err();
        assert!(missing.contains("did not say which version"), "{missing}");
        assert!(missing.contains("2.0.30 or later"), "{missing}");
        let empty = check_version(Some(&info("  "))).unwrap_err();
        assert!(empty.contains("did not say which version"), "{empty}");
        for version in [
            "latest",
            "2",
            "2.4",
            "2.4.3.1",
            "2..3",
            "2.4.x",
            "two.four.three",
            "2.4.-3",
            "-2.4.3",
            "+2.4.3",
            "vv2.4.3",
            "2.4.3 extra",
            "99999999999999999999.0.0",
            "2.4.３",
        ] {
            let message = check_version(Some(&info(version))).unwrap_err();
            assert!(message.contains("cannot read"), "{version}: {message}");
            assert!(message.contains("2.0.30 or later"), "{message}");
        }
        // What the agent sent is repeated only in part, and with control characters escaped.
        let message =
            check_version(Some(&info(&format!("x\u{1b}[31m{}", "9".repeat(500))))).unwrap_err();
        assert!(!message.contains('\u{1b}'), "{message}");
        assert!(message.len() < 400, "{message}");
    }

    #[test]
    fn the_environment_carries_the_config_and_the_project_switch() {
        let agent = OwnedAgent::new("glintdiff-ask");
        let env = environment(
            |key| (key == CONFIG_CONTENT).then(|| r#"{"model":"x/y"}"#.to_string()),
            &agent,
            "Review",
            &block(),
        );
        let keys: Vec<&str> = env.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(
            keys,
            [CONFIG_CONTENT, DISABLE_PROJECT_CONFIG, DISABLE_CLAUDE_CODE]
        );
        assert!(env[1..].iter().all(|(_, value)| value == "1"));
        let config: Value = serde_json::from_str(&env[0].1).unwrap();
        assert_eq!(config["model"], "x/y");
        assert_eq!(config["default_agent"], agent.name());
    }

    #[test]
    fn each_overriding_variable_is_taken_out_of_the_environment() {
        let mut command = Command::new("opencode");
        for variable in OVERRIDING_VARIABLES {
            command.env(variable, "reviewer's value");
        }
        command.env("OPENCODE_MODEL", "kept");
        remove_overrides(&mut command);
        let envs: Vec<(String, Option<String>)> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        for variable in [
            "OPENCODE_PERMISSION",
            "OPENCODE_CONFIG",
            "OPENCODE_CONFIG_DIR",
            "OPENCODE_AUTO_SHARE",
            "OPENCODE_CONFIG_PROJECT_DISABLE",
        ] {
            assert!(
                envs.contains(&(variable.to_string(), None)),
                "{variable} is removed: {envs:?}"
            );
        }
        assert!(envs.contains(&("OPENCODE_MODEL".to_string(), Some("kept".to_string()))));
    }
}
