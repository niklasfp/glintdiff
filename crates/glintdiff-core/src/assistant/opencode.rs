//! What GlintDiff sets for opencode so that a session runs under GlintDiff's permission rules
//! whatever the reviewer's own opencode configuration says: an agent of GlintDiff's own, the
//! configuration that defines it, and the variables that would put other settings over it.
//!
//! opencode merges its configuration documents deeply, and a merged object keeps the key order
//! of the first document that has it. An agent's `permission` object is read in that key order
//! and the last rule that matches decides (seen with opencode 1.18.31). So rules for an agent
//! the reviewer's global configuration already names keep the reviewer's order: a reviewer's
//! `"*"` first, then a tool GlintDiff does not name, outranks GlintDiff's `"*": "deny"`. An
//! agent with a name nobody can know in advance is defined only in the document GlintDiff
//! writes, so its rules are in GlintDiff's order.

use std::process::Command;

use agent_client_protocol::v1::schema::Implementation;
use serde_json::{Map, Value, json};

/// File names under which opencode is installed.
pub(crate) const OPENCODE_PROGRAMS: &[&str] = &["opencode", "opencode-ai"];

/// Variables that put configuration or permissions over what `OPENCODE_CONFIG_CONTENT` sets:
/// another switch for the project's configuration, which opencode reads before
/// `OPENCODE_DISABLE_PROJECT_CONFIG` and so could let the repository's files back in, a
/// permission set of their own, another configuration file or directory, sharing a session
/// without asking, features switched on by name (`OPENCODE_FLAGS`), another home and another
/// managed configuration directory (read for tests, honoured by every build), and the terminal
/// client's own configuration, which can name plugins. Taken out of the environment of every
/// opencode GlintDiff starts with its own agent ([`strip_opencode_overrides`]).
pub(crate) const OPENCODE_OVERRIDING_VARIABLES: &[&str] = &[
    "OPENCODE_CONFIG_PROJECT_DISABLE",
    "OPENCODE_PERMISSION",
    "OPENCODE_CONFIG",
    "OPENCODE_CONFIG_DIR",
    "OPENCODE_AUTO_SHARE",
    "OPENCODE_FLAGS",
    "OPENCODE_TEST_HOME",
    "OPENCODE_CLI_CONFIG_CONTENT",
];

/// opencode's built-in agents that work on files: `build` and `plan`, which a session can be
/// in, and `general` and `explore`, which can be started from them.
const WORKING_AGENTS: &[&str] = &["build", "plan", "general", "explore"];

/// opencode's hidden built-in agents, which only summarise and title a conversation.
const QUIET_AGENTS: &[&str] = &["compaction", "title", "summary"];

/// An agent of GlintDiff's own that a session runs in: its name is the prefix and 16 random
/// hexadecimal digits, new for every launch, so no configuration of the reviewer's can name it
/// beforehand.
///
/// It holds the name the review tools' MCP server is given for the same launch ([`Self::server`])
/// for the same reason. opencode names an MCP tool `<server>_<tool>`, one tool per name, so
/// under a fixed server name a server of the reviewer's own (`glintdiff`, or `glintdiff_get`
/// with a tool `file_diff`) could give a tool the name of a review tool, and the permission
/// that allows the review tools would allow it too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OwnedAgent {
    pub(crate) name: String,
    server: String,
}

/// What the review tools' MCP server is named before its random part ([`OwnedAgent::server`]).
const SERVER_PREFIX: &str = "glintdiff-";

impl OwnedAgent {
    pub(crate) fn new(prefix: &str) -> Self {
        let random = super::private_dir::random_name();
        let server = super::private_dir::random_name();
        Self {
            name: format!("{prefix}{}", &random[..16]),
            server: format!("{SERVER_PREFIX}{}", &server[..16]),
        }
    }

    /// The name of the review tools' MCP server for this launch: `glintdiff-` and 16 random
    /// lowercase hexadecimal digits, characters opencode keeps as they are when it makes a tool
    /// name of it. It is the name given to the agent over ACP, and the only server whose tools
    /// the permission block allows.
    pub(crate) fn server(&self) -> &str {
        &self.server
    }

    /// The review tool a tool call's label names, when the label is exactly
    /// `<server>_<tool>` for this launch's server and a review tool. Nothing else counts: not
    /// another prefix, not the bare tool name, not anything around it.
    pub(crate) fn server_tool(&self, label: &str) -> Option<&'static str> {
        let tool = label
            .strip_prefix(self.server.as_str())?
            .strip_prefix('_')?;
        super::tools::review_tool_specs()
            .into_iter()
            .map(|spec| spec.name)
            .find(|name| *name == tool)
    }

    /// Whether a session mode the agent offers is this agent. opencode names a mode by its
    /// agent; an id that is a URL names it in its fragment.
    pub(crate) fn is_mode(&self, id: &str, name: &str) -> bool {
        let id = id.rsplit_once('#').map_or(id, |(_, fragment)| fragment);
        id == self.name || name == self.name
    }
}

/// The `OPENCODE_CONFIG_CONTENT` of a session in `agent`: the reviewer's own content, if any,
/// with
///
/// - `agent` defined here alone, as a primary agent whose `permission` is `permission` with
///   `"*"` as its first key (`"deny"` unless `permission` says otherwise), so no rule of the
///   reviewer's comes after it,
/// - `default_agent` set to it,
/// - the same `permission` on opencode's built-in agents that work on files, on every agent and
///   mode the reviewer's content names, and at the top level, and everything denied to the
///   hidden agents that summarise and title, for whatever does not run in `agent`,
/// - the reviewer's rules in this document that would come after these taken out
///   (`permissions`, `tools`, and agents written in the newer `agents` shape, which are given
///   the block too),
/// - language servers and formatters switched off, since opencode starts them on its own for
///   the files it opens, and sharing disabled.
///
/// Content that is not a JSON object is replaced.
pub(crate) fn owned_agent_config(
    reviewer: Option<&str>,
    agent: &OwnedAgent,
    permission: Value,
) -> String {
    let mut config = reviewer
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let block = deny_first(permission);
    let nothing = json!({ "*": "deny" });
    let object = config.as_object_mut().expect("an object");
    object.remove("permissions");
    object.remove("tools");
    let mut agents: Vec<String> = WORKING_AGENTS
        .iter()
        .chain(QUIET_AGENTS)
        .map(|name| name.to_string())
        .collect();
    if let Some(named) = object.remove("agents").as_ref().and_then(Value::as_object) {
        agents.extend(named.keys().cloned());
    }
    for (key, mut names) in [("agent", agents), ("mode", Vec::new())] {
        if let Some(named) = object.get(key).and_then(Value::as_object) {
            names.extend(named.keys().cloned());
        }
        if names.is_empty() {
            continue;
        }
        let section = object.entry(key).or_insert_with(|| json!({}));
        if !section.is_object() {
            *section = json!({});
        }
        for name in names {
            let entry = &mut section[name.as_str()];
            if !entry.is_object() {
                *entry = json!({});
            }
            let quiet = key == "agent" && QUIET_AGENTS.contains(&name.as_str());
            entry["permission"] = if quiet {
                nothing.clone()
            } else {
                block.clone()
            };
            if let Some(entry) = entry.as_object_mut() {
                entry.remove("permissions");
                entry.remove("tools");
            }
        }
    }
    config["agent"][agent.name.as_str()] = json!({
        "mode": "primary",
        "description": "GlintDiff",
        "permission": block.clone(),
    });
    config["permission"] = block;
    config["default_agent"] = json!(agent.name);
    config["lsp"] = json!(false);
    config["formatter"] = json!(false);
    config["share"] = json!("disabled");
    config.to_string()
}

/// `permission` with `"*"` as its first key, `"deny"` unless it has one, and its other rules
/// after it in their order. Rules that are not an object are none.
fn deny_first(permission: Value) -> Value {
    let rules = match permission {
        Value::Object(rules) => rules,
        _ => Map::new(),
    };
    let mut ordered = Map::new();
    ordered.insert(
        "*".to_string(),
        rules.get("*").cloned().unwrap_or_else(|| json!("deny")),
    );
    for (key, value) in rules {
        if key != "*" {
            ordered.insert(key, value);
        }
    }
    Value::Object(ordered)
}

/// Takes [`OPENCODE_OVERRIDING_VARIABLES`] out of what `command` passes on, whether it would
/// inherit them or sets them itself. Called after the command's own variables are set.
pub(crate) fn strip_opencode_overrides(command: &mut Command) {
    for name in OPENCODE_OVERRIDING_VARIABLES {
        command.env_remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_owned_agent_has_a_new_name_each_time_and_knows_its_mode() {
        let one = OwnedAgent::new("glintdiff-code-");
        let two = OwnedAgent::new("glintdiff-code-");
        assert_ne!(one, two);
        let random = one.name.strip_prefix("glintdiff-code-").unwrap();
        assert_eq!(random.len(), 16);
        assert!(random.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(one.is_mode(&one.name, "Other"));
        assert!(one.is_mode("x", &one.name));
        assert!(one.is_mode(&format!("https://example.com/modes#{}", one.name), ""));
        assert!(!one.is_mode(&two.name, &two.name));
        assert!(!one.is_mode("build", "Build"));
    }

    /// What opencode makes of an MCP server's name in a tool's name.
    fn sanitised(name: &str) -> String {
        name.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    }

    #[test]
    fn the_mcp_server_gets_a_new_name_that_opencode_keeps_as_it_is() {
        let one = OwnedAgent::new("glintdiff-code-");
        let two = OwnedAgent::new("glintdiff-code-");
        assert_ne!(one.server(), two.server());
        for agent in [&one, &two] {
            let random = agent.server().strip_prefix("glintdiff-").unwrap();
            assert_eq!(random.len(), 16);
            assert!(
                random
                    .chars()
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
            );
            assert_eq!(sanitised(agent.server()), agent.server());
            assert_ne!(agent.server(), agent.name);
        }

        let server = one.server();
        assert_eq!(
            one.server_tool(&format!("{server}_get_file_diff")),
            Some("get_file_diff")
        );
        for near in [
            // A server of the reviewer's named `glintdiff`, or `glintdiff_get` with a tool
            // `file_diff`: both give `glintdiff_get_file_diff`.
            "glintdiff_get_file_diff".to_string(),
            "get_file_diff".to_string(),
            "mcp__glintdiff__get_file_diff".to_string(),
            format!("{}_get_file_diff", two.server()),
            format!("{server}_run_shell"),
            format!("{server}_get_file_diff "),
            format!(" {server}_get_file_diff"),
            format!("{server}__get_file_diff"),
            format!("{server}-get_file_diff"),
            format!("{server}_get_file_diff: src/lib.rs"),
            format!("x{server}_get_file_diff"),
            format!("{}_get_file_diff", server.to_uppercase()),
            format!("{server}_"),
            server.to_string(),
        ] {
            assert_eq!(one.server_tool(&near), None, "{near}");
        }
    }

    #[test]
    fn the_owned_agent_is_defined_here_alone_with_deny_first() {
        let agent = OwnedAgent::new("glintdiff-test-");
        let config: Value = serde_json::from_str(&owned_agent_config(
            Some(r#"{"model":"p/m","default_agent":"build","share":"auto"}"#),
            &agent,
            json!({ "read": "allow", "*": "ask", "task": "deny" }),
        ))
        .unwrap();
        let own = &config["agent"][agent.name.as_str()];
        assert_eq!(own["mode"], "primary");
        let keys: Vec<&str> = own["permission"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["*", "read", "task"]);
        assert_eq!(own["permission"]["*"], "ask");
        assert_eq!(config["default_agent"], agent.name.as_str());
        assert_eq!(config["model"], "p/m");
        assert_eq!(config["share"], "disabled");
        assert_eq!(config["lsp"], false);
        assert_eq!(config["formatter"], false);

        // Without a `"*"` of its own the block denies everything it does not name.
        let config: Value = serde_json::from_str(&owned_agent_config(
            Some("not json"),
            &agent,
            json!({ "read": "allow" }),
        ))
        .unwrap();
        let block = &config["agent"][agent.name.as_str()]["permission"];
        assert_eq!(block.as_object().unwrap().keys().next().unwrap(), "*");
        assert_eq!(block["*"], "deny");
        assert_eq!(config["permission"], *block);
        for name in ["build", "plan", "general", "explore"] {
            assert_eq!(config["agent"][name]["permission"], *block, "{name}");
        }
        for name in ["compaction", "title", "summary"] {
            assert_eq!(config["agent"][name]["permission"], json!({ "*": "deny" }));
        }
    }

    #[test]
    fn variables_that_would_override_the_configuration_are_taken_out() {
        let mut command = Command::new("opencode");
        command
            .env("OPENCODE_CONFIG", "/elsewhere/opencode.json")
            .env("OPENCODE_PERMISSION", r#"{"*":"allow"}"#)
            // Read before `OPENCODE_DISABLE_PROJECT_CONFIG`: set off, it lets the project's
            // configuration back in.
            .env("OPENCODE_CONFIG_PROJECT_DISABLE", "false")
            .env("OPENCODE_FLAGS", "all")
            .env("OPENCODE_TEST_HOME", "/elsewhere")
            .env("OPENCODE_TEST_MANAGED_CONFIG_DIR", "/elsewhere/managed")
            .env("OPENCODE_CLI_CONFIG_CONTENT", r#"{"plugin":["tool"]}"#)
            .env("OPENCODE_MODEL", "p/m");
        strip_opencode_overrides(&mut command);
        let envs: Vec<(String, Option<String>)> = command
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        for name in OPENCODE_OVERRIDING_VARIABLES {
            assert!(
                envs.contains(&(name.to_string(), None)),
                "{name} is not removed: {envs:?}"
            );
        }
        for name in [
            "OPENCODE_CONFIG_PROJECT_DISABLE",
            "OPENCODE_PERMISSION",
            "OPENCODE_CONFIG",
            "OPENCODE_CONFIG_DIR",
            "OPENCODE_AUTO_SHARE",
            "OPENCODE_FLAGS",
            "OPENCODE_TEST_HOME",
            "OPENCODE_TEST_MANAGED_CONFIG_DIR",
            "OPENCODE_CLI_CONFIG_CONTENT",
        ] {
            assert!(OPENCODE_OVERRIDING_VARIABLES.contains(&name), "{name}");
        }
        assert!(envs.contains(&("OPENCODE_MODEL".to_string(), Some("p/m".to_string()))));
    }
}
