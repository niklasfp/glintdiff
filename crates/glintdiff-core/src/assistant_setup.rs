//! Frontend-neutral assistant setup form shared by `glintdiff-tui` and `glintdiff-gui`.
//!
//! Both Settings panels render the rows returned by [`visible_fields`] and edit the
//! `[assistant]` section through the functions here, so they show the same labels, hints, and
//! choices and write identical config. Each backend keeps its own values, so switching back and
//! forth never loses what was typed.

use std::borrow::Cow;

use crate::assistant::code_mode::code_mode_agent;
use crate::config::{
    ACP_AGENT_PRESETS, AssistantBackend, AssistantConfig, AssistantEffort,
    DEFAULT_ANTHROPIC_API_KEY_ENV, DEFAULT_ANTHROPIC_MODEL, DEFAULT_CLAUDE_CODE_COMMAND,
    DEFAULT_OPENAI_API_KEY_ENV, MAX_ASSISTANT_MAX_TOKENS, MIN_ASSISTANT_MAX_TOKENS, OpenAiApi,
    SecretStatus, secret_spec_status,
};

/// One editable row of the assistant setup form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AssistantField {
    Backend,
    ClaudeCommand,
    ClaudeModel,
    AnthropicModel,
    AnthropicApiKey,
    AnthropicBaseUrl,
    AnthropicEffort,
    AnthropicMaxTokens,
    AnthropicRefusalFallback,
    OpenAiApi,
    OpenAiModel,
    OpenAiBaseUrl,
    OpenAiApiKey,
    OpenAiMaxTokens,
    AcpAgent,
    AcpCommand,
    AcpModel,
    PersistHistory,
    AllowCodeMode,
}

/// Label of the [`AssistantField::AcpAgent`] option for a command that matches no preset.
pub const CUSTOM_ACP_AGENT: &str = "Custom";

/// How a row is edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    /// One of a fixed list of options (cycle or pick).
    Choice,
    /// On/off switch.
    Toggle,
    /// Free text.
    Text,
    /// A secret *reference*: env var name or `keychain:<service>`, never the secret itself.
    Secret,
}

/// Display metadata for a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldInfo {
    pub label: &'static str,
    /// Short explanation shown next to the field.
    pub hint: &'static str,
    /// Example or default shown while the field is empty.
    pub placeholder: &'static str,
}

impl AssistantField {
    /// Every text or secret field.
    pub const TEXT_FIELDS: [Self; 12] = [
        Self::ClaudeCommand,
        Self::ClaudeModel,
        Self::AnthropicModel,
        Self::AnthropicApiKey,
        Self::AnthropicBaseUrl,
        Self::AnthropicMaxTokens,
        Self::OpenAiModel,
        Self::OpenAiBaseUrl,
        Self::OpenAiApiKey,
        Self::OpenAiMaxTokens,
        Self::AcpCommand,
        Self::AcpModel,
    ];

    /// Stable identifier used in element keys.
    pub fn key(self) -> &'static str {
        match self {
            Self::Backend => "backend",
            Self::ClaudeCommand => "claude-command",
            Self::ClaudeModel => "claude-model",
            Self::AnthropicModel => "anthropic-model",
            Self::AnthropicApiKey => "anthropic-api-key",
            Self::AnthropicBaseUrl => "anthropic-base-url",
            Self::AnthropicEffort => "anthropic-effort",
            Self::AnthropicMaxTokens => "anthropic-max-tokens",
            Self::AnthropicRefusalFallback => "anthropic-refusal-fallback",
            Self::OpenAiApi => "openai-api",
            Self::OpenAiModel => "openai-model",
            Self::OpenAiBaseUrl => "openai-base-url",
            Self::OpenAiApiKey => "openai-api-key",
            Self::OpenAiMaxTokens => "openai-max-tokens",
            Self::AcpAgent => "acp-agent",
            Self::AcpCommand => "acp-command",
            Self::AcpModel => "acp-model",
            Self::PersistHistory => "persist-history",
            Self::AllowCodeMode => "allow-code-mode",
        }
    }

    pub fn kind(self) -> FieldKind {
        match self {
            Self::Backend | Self::AnthropicEffort | Self::OpenAiApi | Self::AcpAgent => {
                FieldKind::Choice
            }
            Self::AnthropicRefusalFallback | Self::PersistHistory | Self::AllowCodeMode => {
                FieldKind::Toggle
            }
            Self::AnthropicApiKey | Self::OpenAiApiKey => FieldKind::Secret,
            _ => FieldKind::Text,
        }
    }

    pub fn info(self) -> FieldInfo {
        let (label, hint, placeholder) = match self {
            Self::Backend => ("Backend", "who answers review questions", ""),
            Self::ClaudeCommand => (
                "Claude Code command",
                "executable name or path",
                DEFAULT_CLAUDE_CODE_COMMAND,
            ),
            Self::ClaudeModel => (
                "Model",
                "alias or id; blank uses Claude Code's default",
                "opus",
            ),
            Self::AnthropicModel => ("Model", "Anthropic model id", DEFAULT_ANTHROPIC_MODEL),
            Self::AnthropicApiKey => (
                "API key env / keychain",
                "env var name or keychain:<service>",
                DEFAULT_ANTHROPIC_API_KEY_ENV,
            ),
            Self::AnthropicBaseUrl => (
                "Base URL",
                "gateway or proxy (optional)",
                "https://api.anthropic.com",
            ),
            Self::AnthropicEffort => ("Reasoning effort", "depth vs. speed and cost", ""),
            Self::AnthropicMaxTokens => ("Max output tokens", "per response, 256-128000", "32000"),
            Self::AnthropicRefusalFallback => (
                "Fallback on refusal",
                "retry declined requests on Anthropic's fallback model",
                "",
            ),
            Self::OpenAiApi => ("API", "endpoint style", ""),
            Self::OpenAiModel => ("Model", "model name on the server", "gpt-5.1"),
            Self::OpenAiBaseUrl => (
                "Base URL",
                "OpenAI, Azure, OpenRouter, LiteLLM, Ollama, vLLM, LM Studio",
                "https://api.openai.com/v1",
            ),
            Self::OpenAiApiKey => (
                "API key env / keychain",
                "env var name or keychain:<service> (optional for local servers)",
                DEFAULT_OPENAI_API_KEY_ENV,
            ),
            Self::OpenAiMaxTokens => (
                "Max output tokens",
                "blank uses the server default",
                "(server default)",
            ),
            Self::AcpAgent => ("Agent", "fills in the command for a known agent", ""),
            Self::AcpCommand => (
                "Agent command",
                "starts the agent in ACP mode over stdio",
                "opencode acp",
            ),
            Self::AcpModel => (
                "Model",
                "picked when the agent offers a choice; blank uses its default",
                "agent default",
            ),
            Self::PersistHistory => (
                "Keep conversation",
                "store the chat in .git/glintdiff.db, shared by TUI and GUI",
                "",
            ),
            Self::AllowCodeMode => (
                "Allow Code Mode",
                "In a worktree you trust, the agent may edit files and run commands. It asks \
                 before each one.",
                "",
            ),
        };
        FieldInfo {
            label,
            hint,
            placeholder,
        }
    }
}

/// What the status line says when an agent was stopped because Settings names another one now
/// ([`crate::config::AssistantConfig::agent`]).
pub const AGENT_CHANGED_MESSAGE: &str = "Stopped the agent: the assistant was changed in Settings.";

/// Words a settings search finds the "Allow Code Mode" row by, next to what it says.
pub const CODE_MODE_SEARCH_TERMS: &str = "allow code mode agent edit files run commands";

/// Why a row has no effect with the assistant as it is set up, when that is so: "Allow Code
/// Mode" while the chosen assistant has none. The row can be changed all the same.
pub fn note(cfg: &AssistantConfig, field: AssistantField) -> Option<Cow<'static, str>> {
    match field {
        AssistantField::AllowCodeMode => {
            code_mode_agent(cfg).err().map(|refusal| refusal.sentence())
        }
        _ => None,
    }
}

/// Rows to show for the selected backend, starting with the backend picker. "Allow Code Mode"
/// is last, for every backend, so it can be found whichever assistant is chosen.
pub fn visible_fields(cfg: &AssistantConfig) -> Vec<AssistantField> {
    use AssistantField as F;
    let mut fields = vec![F::Backend];
    match cfg.backend {
        AssistantBackend::Off => {}
        AssistantBackend::ClaudeCode => fields.extend([F::ClaudeCommand, F::ClaudeModel]),
        AssistantBackend::Anthropic => fields.extend([
            F::AnthropicModel,
            F::AnthropicApiKey,
            F::AnthropicBaseUrl,
            F::AnthropicEffort,
            F::AnthropicMaxTokens,
            F::AnthropicRefusalFallback,
        ]),
        AssistantBackend::OpenAi => fields.extend([
            F::OpenAiApi,
            F::OpenAiModel,
            F::OpenAiBaseUrl,
            F::OpenAiApiKey,
            F::OpenAiMaxTokens,
        ]),
        AssistantBackend::Acp => fields.extend([F::AcpAgent, F::AcpCommand, F::AcpModel]),
    }
    if cfg.backend != AssistantBackend::Off {
        fields.push(F::PersistHistory);
    }
    fields.push(F::AllowCodeMode);
    fields
}

/// Option labels of a [`FieldKind::Choice`] field, in display order.
pub fn choices(field: AssistantField) -> Vec<&'static str> {
    match field {
        AssistantField::Backend => AssistantBackend::ALL.iter().map(|b| b.label()).collect(),
        AssistantField::AnthropicEffort => AssistantEffort::ALL.iter().map(|e| e.label()).collect(),
        AssistantField::OpenAiApi => OpenAiApi::ALL.iter().map(|a| a.label()).collect(),
        AssistantField::AcpAgent => acp_agent_choices(),
        _ => Vec::new(),
    }
}

fn acp_agent_choices() -> Vec<&'static str> {
    ACP_AGENT_PRESETS
        .iter()
        .map(|p| p.label)
        .chain([CUSTOM_ACP_AGENT])
        .collect()
}

/// Compact option labels of a choice field for segmented controls, in the same order as
/// [`choices`].
pub fn short_choices(field: AssistantField) -> Vec<&'static str> {
    match field {
        AssistantField::Backend => AssistantBackend::ALL
            .iter()
            .map(|b| b.short_label())
            .collect(),
        AssistantField::AnthropicEffort => AssistantEffort::ALL
            .iter()
            .map(|e| e.short_label())
            .collect(),
        AssistantField::OpenAiApi => OpenAiApi::ALL.iter().map(|a| a.short_label()).collect(),
        AssistantField::AcpAgent => ACP_AGENT_PRESETS
            .iter()
            .map(|p| p.short_label)
            .chain([CUSTOM_ACP_AGENT])
            .collect(),
        _ => Vec::new(),
    }
}

/// Index of the selected option of a choice field.
pub fn choice_index(cfg: &AssistantConfig, field: AssistantField) -> usize {
    match field {
        AssistantField::Backend => position(&AssistantBackend::ALL, cfg.backend),
        AssistantField::AnthropicEffort => position(&AssistantEffort::ALL, cfg.anthropic.effort),
        AssistantField::OpenAiApi => position(&OpenAiApi::ALL, cfg.openai.api),
        AssistantField::AcpAgent => cfg
            .acp
            .preset()
            .and_then(|preset| ACP_AGENT_PRESETS.iter().position(|p| p == preset))
            .unwrap_or(ACP_AGENT_PRESETS.len()),
        _ => 0,
    }
}

/// Selects option `index` of a choice field (out-of-range indices are ignored).
pub fn set_choice_index(cfg: &mut AssistantConfig, field: AssistantField, index: usize) {
    match field {
        AssistantField::Backend => {
            if let Some(v) = AssistantBackend::ALL.get(index) {
                cfg.backend = *v;
            }
        }
        AssistantField::AnthropicEffort => {
            if let Some(v) = AssistantEffort::ALL.get(index) {
                cfg.anthropic.effort = *v;
            }
        }
        AssistantField::OpenAiApi => {
            if let Some(v) = OpenAiApi::ALL.get(index) {
                cfg.openai.api = *v;
            }
        }
        AssistantField::AcpAgent => {
            if let Some(preset) = ACP_AGENT_PRESETS.get(index) {
                cfg.acp.command = preset.command.to_string();
            } else if index == ACP_AGENT_PRESETS.len() && cfg.acp.preset().is_some() {
                // Custom: clear the preset's command so the reviewer types their own.
                cfg.acp.command.clear();
            }
        }
        _ => {}
    }
}

/// Steps a choice field forwards or backwards (wrapping) or flips a toggle.
pub fn cycle(cfg: &mut AssistantConfig, field: AssistantField, delta: i32) {
    match field.kind() {
        FieldKind::Choice => {
            let len = choices(field).len() as i32;
            if len > 0 {
                let next = (choice_index(cfg, field) as i32 + delta).rem_euclid(len);
                set_choice_index(cfg, field, next as usize);
            }
        }
        FieldKind::Toggle => set_toggle(cfg, field, !toggle_value(cfg, field)),
        FieldKind::Text | FieldKind::Secret => {}
    }
}

/// Current state of a toggle field.
pub fn toggle_value(cfg: &AssistantConfig, field: AssistantField) -> bool {
    match field {
        AssistantField::AnthropicRefusalFallback => cfg.anthropic.refusal_fallback,
        AssistantField::PersistHistory => cfg.persist_history,
        AssistantField::AllowCodeMode => cfg.allow_code_mode,
        _ => false,
    }
}

pub fn set_toggle(cfg: &mut AssistantConfig, field: AssistantField, on: bool) {
    match field {
        AssistantField::AnthropicRefusalFallback => cfg.anthropic.refusal_fallback = on,
        AssistantField::PersistHistory => cfg.persist_history = on,
        AssistantField::AllowCodeMode => cfg.allow_code_mode = on,
        _ => {}
    }
}

/// Current value of a field as text: the stored text for text and secret fields, the option
/// label for choices, and `"On"` / `"Off"` for toggles.
pub fn value(cfg: &AssistantConfig, field: AssistantField) -> String {
    use AssistantField as F;
    let opt = |v: &Option<String>| v.clone().unwrap_or_default();
    match field {
        F::Backend => cfg.backend.label().to_string(),
        F::ClaudeCommand => cfg.claude_code.command.clone(),
        F::ClaudeModel => opt(&cfg.claude_code.model),
        F::AnthropicModel => cfg.anthropic.model.clone(),
        F::AnthropicApiKey => opt(&cfg.anthropic.api_key_env),
        F::AnthropicBaseUrl => opt(&cfg.anthropic.base_url),
        F::AnthropicEffort => cfg.anthropic.effort.label().to_string(),
        F::AnthropicMaxTokens => cfg.anthropic.max_tokens.to_string(),
        F::OpenAiApi => cfg.openai.api.label().to_string(),
        F::OpenAiModel => cfg.openai.model.clone(),
        F::OpenAiBaseUrl => opt(&cfg.openai.base_url),
        F::OpenAiApiKey => opt(&cfg.openai.api_key_env),
        F::OpenAiMaxTokens => cfg
            .openai
            .max_output_tokens
            .map(|n| n.to_string())
            .unwrap_or_default(),
        F::AcpAgent => choices(field)[choice_index(cfg, field)].to_string(),
        F::AcpCommand => cfg.acp.command.clone(),
        F::AcpModel => opt(&cfg.acp.model),
        F::AnthropicRefusalFallback | F::PersistHistory | F::AllowCodeMode => {
            if toggle_value(cfg, field) {
                "On"
            } else {
                "Off"
            }
            .to_string()
        }
    }
}

/// Sets a text or secret field from user input (trimmed). Numeric fields reject anything that
/// is not a number in range and leave the config unchanged.
pub fn set_text(
    cfg: &mut AssistantConfig,
    field: AssistantField,
    input: &str,
) -> Result<(), String> {
    use AssistantField as F;
    let text = input.trim();
    let opt = || (!text.is_empty()).then(|| text.to_string());
    match field {
        F::ClaudeCommand => {
            cfg.claude_code.command = if text.is_empty() {
                DEFAULT_CLAUDE_CODE_COMMAND.to_string()
            } else {
                text.to_string()
            };
        }
        F::ClaudeModel => cfg.claude_code.model = opt(),
        F::AnthropicModel => {
            cfg.anthropic.model = if text.is_empty() {
                DEFAULT_ANTHROPIC_MODEL.to_string()
            } else {
                text.to_string()
            };
        }
        F::AnthropicApiKey => cfg.anthropic.api_key_env = opt(),
        F::AnthropicBaseUrl => cfg.anthropic.base_url = opt(),
        F::AnthropicMaxTokens => cfg.anthropic.max_tokens = parse_tokens(text)?,
        F::OpenAiModel => cfg.openai.model = text.to_string(),
        F::OpenAiBaseUrl => cfg.openai.base_url = opt(),
        F::OpenAiApiKey => cfg.openai.api_key_env = opt(),
        F::OpenAiMaxTokens => {
            cfg.openai.max_output_tokens = if text.is_empty() {
                None
            } else {
                Some(parse_tokens(text)?)
            };
        }
        F::AcpCommand => cfg.acp.command = text.to_string(),
        F::AcpModel => cfg.acp.model = opt(),
        F::Backend
        | F::AcpAgent
        | F::AnthropicEffort
        | F::OpenAiApi
        | F::AnthropicRefusalFallback
        | F::PersistHistory
        | F::AllowCodeMode => {}
    }
    Ok(())
}

fn parse_tokens(text: &str) -> Result<u32, String> {
    text.parse::<u32>()
        .ok()
        .filter(|n| (MIN_ASSISTANT_MAX_TOKENS..=MAX_ASSISTANT_MAX_TOKENS).contains(n))
        .ok_or_else(|| {
            format!(
                "Enter a number between {MIN_ASSISTANT_MAX_TOKENS} and {MAX_ASSISTANT_MAX_TOKENS}."
            )
        })
}

fn position<T: PartialEq + Copy>(all: &[T], current: T) -> usize {
    all.iter().position(|v| *v == current).unwrap_or(0)
}

/// Plain-language explanation of the selected backend.
pub fn help(cfg: &AssistantConfig) -> &'static str {
    match cfg.backend {
        AssistantBackend::Off => "The assistant is off. Nothing is sent anywhere.",
        AssistantBackend::ClaudeCode => {
            "Runs your installed Claude Code headless (claude -p) with its own sign-in. It gets \
             GlintDiff's review tools only: no file edits, no shell."
        }
        AssistantBackend::Anthropic => {
            "Calls the Anthropic Messages API directly with your API key."
        }
        AssistantBackend::OpenAi => {
            "Calls any OpenAI-compatible server: OpenAI, Azure OpenAI, OpenRouter, LiteLLM, \
             Ollama, vLLM, or LM Studio."
        }
        AssistantBackend::Acp if crate::assistant::acp::runs_opencode(&cfg.acp.command) => {
            "Runs your installed opencode, 2.0.30 or later, with its own sign-in, in an agent of \
             GlintDiff's own that may call GlintDiff's review tools only: file edits, shell \
             commands and other tools are refused, and an answer stops if opencode runs one. An \
             older opencode is refused before a session starts."
        }
        AssistantBackend::Acp => {
            "Runs an agent that speaks the Agent Client Protocol (agy, opencode, Gemini CLI, \
             Claude Code through claude-agent-acp, Grok) with its own sign-in. It may call \
             GlintDiff's review tools only: file edits, shell commands and other tools are \
             refused, and an answer stops if the agent runs one without asking."
        }
    }
}

/// Whether an agent was chosen and nothing says how to start it: `config.toml` refuses that.
/// An app that applies each choice at once keeps it in its form until there is a command.
pub fn agent_is_open(cfg: &AssistantConfig) -> bool {
    cfg.backend == AssistantBackend::Acp && cfg.acp.command.trim().is_empty()
}

/// `cfg` as the form shows it while an agent is being chosen that has no command yet.
pub fn with_open_agent(cfg: &AssistantConfig) -> AssistantConfig {
    let mut shown = cfg.clone();
    shown.backend = AssistantBackend::Acp;
    shown.acp.command.clear();
    shown
}

/// The program a command starts, for a sentence that names it: a command line can hold a key,
/// before the program and behind it.
pub fn program_name(command: &str) -> String {
    let is_variable = |word: &String| {
        word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
    };
    let words = crate::provider_setup::split_command_line(command);
    let mut words = words.into_iter().skip_while(is_variable);
    let program = words.next().unwrap_or_default();
    let name = program.rsplit(['/', '\\']).next().unwrap_or_default();
    name.to_string()
}

/// What the form says while [`agent_is_open`]: what is missing, and what answers until then.
pub fn open_agent_note(in_use: &AssistantConfig) -> String {
    let until = match in_use.backend {
        AssistantBackend::Off => "The assistant stays off until then.".to_string(),
        AssistantBackend::Acp if agent_is_open(in_use) => {
            "The assistant cannot answer until then.".to_string()
        }
        AssistantBackend::Acp => {
            format!(
                "“{}” stays in use until then.",
                program_name(&in_use.acp.command)
            )
        }
        backend => format!("{} stays in use until then.", backend.short_label()),
    };
    format!("Pick an agent or enter the command that starts it. {until}")
}

/// What is still missing before the selected backend can work, if anything.
pub fn problem(cfg: &AssistantConfig) -> Option<&'static str> {
    match cfg.backend {
        AssistantBackend::Acp if cfg.acp.command.trim().is_empty() => {
            Some("Pick an agent or enter the command that starts it in ACP mode.")
        }
        AssistantBackend::OpenAi if cfg.openai.model.trim().is_empty() => {
            Some("Enter the model name to finish setup.")
        }
        AssistantBackend::Anthropic
            if secret_status(cfg, AssistantField::AnthropicApiKey) == SecretStatus::Missing
                && cfg.anthropic.base_url.is_none() =>
        {
            Some("The API key environment variable is not set in this session.")
        }
        AssistantBackend::OpenAi
            if secret_status(cfg, AssistantField::OpenAiApiKey) == SecretStatus::Missing
                && cfg.openai.base_url.is_none() =>
        {
            Some("The API key environment variable is not set in this session.")
        }
        _ => None,
    }
}

/// [`problem`] for a view that asks in every frame: it never looks into the keychain, so a key
/// that is kept there counts as set.
pub fn problem_at_a_glance(cfg: &AssistantConfig) -> Option<&'static str> {
    let key = match cfg.backend {
        AssistantBackend::Anthropic => cfg.anthropic.api_key_env.as_deref(),
        AssistantBackend::OpenAi => cfg.openai.api_key_env.as_deref(),
        _ => None,
    };
    let in_keychain = key.is_some_and(|key| key.trim_start().starts_with("keychain:"));
    let model_missing = cfg.backend == AssistantBackend::OpenAi && cfg.openai.model.trim() == "";
    if in_keychain && !model_missing {
        return None;
    }
    problem(cfg)
}

/// Resolution status of a secret reference field, falling back to the backend's default
/// environment variable when the field is empty. Never exposes the secret.
pub fn secret_status(cfg: &AssistantConfig, field: AssistantField) -> SecretStatus {
    let (configured, default) = match field {
        AssistantField::AnthropicApiKey => (
            cfg.anthropic.api_key_env.as_deref(),
            DEFAULT_ANTHROPIC_API_KEY_ENV,
        ),
        AssistantField::OpenAiApiKey => (
            cfg.openai.api_key_env.as_deref(),
            DEFAULT_OPENAI_API_KEY_ENV,
        ),
        _ => return SecretStatus::Unset,
    };
    let spec = configured
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default);
    secret_spec_status(Some(spec))
}

#[cfg(test)]
mod tests {
    use super::*;
    use AssistantField as F;

    #[test]
    fn a_glance_at_the_setup_takes_a_key_in_the_keychain_for_set() {
        let mut cfg = AssistantConfig {
            backend: AssistantBackend::OpenAi,
            ..AssistantConfig::default()
        };
        cfg.openai.model = String::new();
        cfg.openai.api_key_env = Some("keychain:glintdiff-test-no-such-entry".to_string());
        assert_eq!(problem_at_a_glance(&cfg), problem(&cfg));
        assert!(problem_at_a_glance(&cfg).is_some(), "the model is missing");
        cfg.openai.model = "a-model".to_string();
        assert_eq!(problem_at_a_glance(&cfg), None);
        cfg.openai.api_key_env = Some("GLINTDIFF_TEST_NO_SUCH_KEY".to_string());
        assert_eq!(problem_at_a_glance(&cfg), problem(&cfg));
        assert_eq!(problem_at_a_glance(&AssistantConfig::default()), None);
    }

    #[test]
    fn a_command_is_named_by_its_program_alone() {
        for command in [
            "my-agent --api-key secret",
            "/opt/tools/my-agent --acp",
            "API_KEY=secret OTHER='a b' my-agent",
            "'/opt/my tools/my-agent' secret",
            "C:/tools/my-agent",
        ] {
            assert_eq!(program_name(command), "my-agent", "{command}");
        }
        assert_eq!(program_name(" "), "");
        let mut in_use = AssistantConfig {
            backend: AssistantBackend::Acp,
            ..AssistantConfig::default()
        };
        in_use.acp.command = "my-agent --api-key secret".to_string();
        let note = open_agent_note(&in_use);
        assert!(note.contains("“my-agent” stays in use"), "{note}");
    }

    #[test]
    fn visible_rows_follow_the_selected_backend() {
        let mut cfg = AssistantConfig::default();
        assert_eq!(visible_fields(&cfg), vec![F::Backend, F::AllowCodeMode]);
        assert!(help(&cfg).contains("off"));

        cycle(&mut cfg, F::Backend, 1);
        assert_eq!(cfg.backend, AssistantBackend::ClaudeCode);
        assert_eq!(
            visible_fields(&cfg),
            vec![
                F::Backend,
                F::ClaudeCommand,
                F::ClaudeModel,
                F::PersistHistory,
                F::AllowCodeMode
            ]
        );
        assert!(help(&cfg).contains("claude -p"));

        cycle(&mut cfg, F::Backend, 1);
        assert_eq!(cfg.backend, AssistantBackend::Anthropic);
        assert_eq!(visible_fields(&cfg).len(), 9);
        assert!(visible_fields(&cfg).contains(&F::AnthropicEffort));

        cycle(&mut cfg, F::Backend, 1);
        assert_eq!(cfg.backend, AssistantBackend::OpenAi);
        assert!(visible_fields(&cfg).contains(&F::OpenAiApi));
        assert_eq!(problem(&cfg), Some("Enter the model name to finish setup."));

        cycle(&mut cfg, F::Backend, 1);
        assert_eq!(cfg.backend, AssistantBackend::Acp);
        assert_eq!(
            visible_fields(&cfg),
            vec![
                F::Backend,
                F::AcpAgent,
                F::AcpCommand,
                F::AcpModel,
                F::PersistHistory,
                F::AllowCodeMode
            ]
        );
        assert!(help(&cfg).contains("Agent Client Protocol"));

        cycle(&mut cfg, F::Backend, 1);
        assert_eq!(cfg.backend, AssistantBackend::Off);
        cycle(&mut cfg, F::Backend, -2);
        assert_eq!(cfg.backend, AssistantBackend::OpenAi);

        assert_eq!(
            choices(F::Backend),
            vec![
                "Off",
                "Claude Code (CLI)",
                "Anthropic API",
                "OpenAI-compatible API",
                "ACP agent"
            ]
        );
        assert_eq!(
            short_choices(F::Backend),
            vec!["Off", "Claude Code", "Anthropic", "OpenAI", "ACP"]
        );
        for field in [F::Backend, F::AnthropicEffort, F::OpenAiApi, F::AcpAgent] {
            assert_eq!(short_choices(field).len(), choices(field).len());
        }
        assert_eq!(choice_index(&cfg, F::Backend), 3);
        set_choice_index(&mut cfg, F::Backend, 1);
        assert_eq!(cfg.backend, AssistantBackend::ClaudeCode);
        set_choice_index(&mut cfg, F::Backend, 99);
        assert_eq!(cfg.backend, AssistantBackend::ClaudeCode);
    }

    #[test]
    fn allow_code_mode_is_a_switch_for_every_backend_and_says_when_it_has_no_effect() {
        let mut cfg = AssistantConfig::default();
        assert_eq!(value(&cfg, F::AllowCodeMode), "Off");
        assert_eq!(F::AllowCodeMode.kind(), FieldKind::Toggle);
        for backend in AssistantBackend::ALL {
            cfg.backend = backend;
            assert_eq!(visible_fields(&cfg).last(), Some(&F::AllowCodeMode));
            let refusal = code_mode_agent(&cfg).unwrap_err();
            assert_eq!(note(&cfg, F::AllowCodeMode), Some(refusal.sentence()));
            cycle(&mut cfg, F::AllowCodeMode, 1);
        }
        // Five changes from off.
        assert!(cfg.allow_code_mode);
        assert_eq!(value(&cfg, F::AllowCodeMode), "On");
        cfg.backend = AssistantBackend::Acp;
        cfg.acp.command = "opencode acp".to_string();
        assert_eq!(note(&cfg, F::AllowCodeMode), None);
        assert_eq!(note(&cfg, F::Backend), None);
    }

    #[test]
    fn text_choice_and_toggle_edits_write_through_to_config() {
        let mut cfg = AssistantConfig::default();

        set_text(&mut cfg, F::OpenAiModel, "  llama3.3  ").unwrap();
        set_text(&mut cfg, F::OpenAiBaseUrl, "http://localhost:11434/v1").unwrap();
        set_text(&mut cfg, F::OpenAiMaxTokens, "4096").unwrap();
        assert_eq!(cfg.openai.model, "llama3.3");
        assert_eq!(cfg.openai.max_output_tokens, Some(4096));
        assert_eq!(value(&cfg, F::OpenAiMaxTokens), "4096");
        set_text(&mut cfg, F::OpenAiMaxTokens, "").unwrap();
        assert_eq!(cfg.openai.max_output_tokens, None);
        assert!(set_text(&mut cfg, F::OpenAiMaxTokens, "lots").is_err());
        assert!(set_text(&mut cfg, F::AnthropicMaxTokens, "12").is_err());
        assert_eq!(cfg.anthropic.max_tokens, 32_000);

        // Clearing a field with a default restores the default instead of leaving it blank.
        set_text(&mut cfg, F::AnthropicModel, "").unwrap();
        assert_eq!(cfg.anthropic.model, DEFAULT_ANTHROPIC_MODEL);
        set_text(&mut cfg, F::ClaudeCommand, " ").unwrap();
        assert_eq!(cfg.claude_code.command, "claude");
        set_text(&mut cfg, F::ClaudeModel, "opus").unwrap();
        assert_eq!(value(&cfg, F::ClaudeModel), "opus");
        set_text(&mut cfg, F::ClaudeModel, "").unwrap();
        assert_eq!(cfg.claude_code.model, None);

        cycle(&mut cfg, F::AnthropicEffort, 1);
        assert_eq!(cfg.anthropic.effort, AssistantEffort::Xhigh);
        assert_eq!(value(&cfg, F::AnthropicEffort), "Extra high");
        cycle(&mut cfg, F::OpenAiApi, 1);
        assert_eq!(cfg.openai.api, OpenAiApi::Responses);
        cycle(&mut cfg, F::PersistHistory, 1);
        assert!(!cfg.persist_history);
        assert_eq!(value(&cfg, F::PersistHistory), "Off");
        cycle(&mut cfg, F::AnthropicRefusalFallback, -1);
        assert!(!cfg.anthropic.refusal_fallback);

        // Values typed for one backend survive switching to another and back.
        cfg.backend = AssistantBackend::Anthropic;
        cfg.backend = AssistantBackend::OpenAi;
        assert_eq!(cfg.openai.model, "llama3.3");
    }

    #[test]
    fn an_agent_without_a_command_is_open_and_says_who_answers_until_then() {
        let mut cfg = AssistantConfig::default();
        assert!(!agent_is_open(&cfg));
        for (backend, in_use) in [
            (AssistantBackend::Off, "The assistant stays off until then."),
            (
                AssistantBackend::ClaudeCode,
                "Claude Code stays in use until then.",
            ),
            (AssistantBackend::OpenAi, "OpenAI stays in use until then."),
        ] {
            cfg.backend = backend;
            let shown = with_open_agent(&cfg);
            assert!(agent_is_open(&shown));
            assert_eq!(shown.claude_code, cfg.claude_code);
            assert!(open_agent_note(&cfg).ends_with(in_use));
        }
        cfg.backend = AssistantBackend::Acp;
        assert!(open_agent_note(&cfg).ends_with("The assistant cannot answer until then."));
        cfg.acp.command = "my-agent --acp".to_string();
        assert!(!agent_is_open(&cfg));
        assert!(open_agent_note(&cfg).ends_with("“my-agent” stays in use until then."));
    }

    #[test]
    fn acp_agent_presets_fill_in_the_command() {
        let mut cfg = AssistantConfig {
            backend: AssistantBackend::Acp,
            ..AssistantConfig::default()
        };
        let mut expected = vec![
            "agy",
            "opencode",
            "Gemini CLI",
            "Claude Code (ACP adapter)",
            "Grok",
        ];
        // Offered where GlintDiff can start it in a private directory.
        if cfg!(unix) {
            expected.push("GitHub Copilot");
            expected.push("Codex (ACP adapter)");
        }
        expected.push("Custom");
        assert_eq!(choices(F::AcpAgent), expected);
        assert_eq!(short_choices(F::AcpAgent).len(), expected.len());
        let custom = expected.len() - 1;
        // Nothing configured yet: Custom, and setup is not finished.
        assert_eq!(value(&cfg, F::AcpAgent), "Custom");
        assert!(problem(&cfg).unwrap().contains("ACP mode"));

        set_choice_index(&mut cfg, F::AcpAgent, 1);
        assert_eq!(cfg.acp.command, "opencode acp");
        assert_eq!(value(&cfg, F::AcpAgent), "opencode");
        assert_eq!(problem(&cfg), None);
        // The opencode preset says which versions are started, the one GlintDiff checks.
        let (major, minor, patch) = crate::assistant::opencode::MIN_VERSION;
        assert!(
            help(&cfg).contains(&format!("opencode, {major}.{minor}.{patch} or later")),
            "{}",
            help(&cfg)
        );
        cycle(&mut cfg, F::AcpAgent, 1);
        assert_eq!(cfg.acp.command, "gemini --acp");
        assert!(help(&cfg).starts_with("Runs an agent that speaks"));
        // Any command that starts opencode is held to its version, so it says so too.
        cfg.acp.command = "npx -y opencode-ai@latest acp".to_string();
        assert!(help(&cfg).contains("2.0.30 or later"), "{}", help(&cfg));
        cfg.acp.command = "gemini --acp".to_string();
        cycle(&mut cfg, F::AcpAgent, -2);
        assert_eq!(cfg.acp.command, "agy acp");

        // Typing a command that matches a preset selects it; anything else is Custom.
        set_text(&mut cfg, F::AcpCommand, "  claude-agent-acp ").unwrap();
        assert_eq!(value(&cfg, F::AcpAgent), "Claude Code (ACP adapter)");
        set_text(&mut cfg, F::AcpCommand, "my-agent --stdio").unwrap();
        assert_eq!(choice_index(&cfg, F::AcpAgent), custom);
        // Picking Custom keeps a command the reviewer typed, but clears a preset's command.
        set_choice_index(&mut cfg, F::AcpAgent, custom);
        assert_eq!(cfg.acp.command, "my-agent --stdio");
        set_choice_index(&mut cfg, F::AcpAgent, 4);
        assert_eq!(
            cfg.acp.command,
            "grok --permission-mode default agent stdio"
        );
        set_choice_index(&mut cfg, F::AcpAgent, custom);
        assert_eq!(cfg.acp.command, "");

        // The Copilot preset carries the option that leaves it the review tools only.
        #[cfg(unix)]
        {
            set_choice_index(&mut cfg, F::AcpAgent, 5);
            assert_eq!(value(&cfg, F::AcpAgent), "GitHub Copilot");
            assert_eq!(
                cfg.acp.command,
                "copilot --acp --stdio --available-tools=glintdiff"
            );
            assert_eq!(problem(&cfg), None);
            set_choice_index(&mut cfg, F::AcpAgent, custom);
            assert_eq!(cfg.acp.command, "");

            // So does the Codex preset, through the environment it is started with.
            set_choice_index(&mut cfg, F::AcpAgent, 6);
            assert_eq!(value(&cfg, F::AcpAgent), "Codex (ACP adapter)");
            assert_eq!(cfg.acp.command, "codex-acp");
            assert_eq!(problem(&cfg), None);
            set_choice_index(&mut cfg, F::AcpAgent, custom);
            assert_eq!(cfg.acp.command, "");
        }

        set_text(&mut cfg, F::AcpModel, " gemini-3-pro ").unwrap();
        assert_eq!(cfg.acp.model.as_deref(), Some("gemini-3-pro"));
        set_text(&mut cfg, F::AcpModel, "").unwrap();
        assert_eq!(cfg.acp.model, None);
    }

    #[test]
    fn secret_fields_hold_references_and_report_status_without_values() {
        let mut cfg = AssistantConfig {
            backend: AssistantBackend::Anthropic,
            ..AssistantConfig::default()
        };
        assert_eq!(F::AnthropicApiKey.kind(), FieldKind::Secret);
        assert_eq!(F::AnthropicApiKey.info().placeholder, "ANTHROPIC_API_KEY");

        set_text(&mut cfg, F::AnthropicApiKey, "GLINTDIFF_TEST_UNSET_KEY_42").unwrap();
        assert_eq!(
            secret_status(&cfg, F::AnthropicApiKey),
            SecretStatus::Missing
        );
        assert!(problem(&cfg).unwrap().contains("not set"));

        set_text(&mut cfg, F::AnthropicApiKey, "PATH").unwrap();
        assert_eq!(
            secret_status(&cfg, F::AnthropicApiKey),
            SecretStatus::Resolved
        );
        assert_eq!(problem(&cfg), None);

        set_text(&mut cfg, F::AnthropicApiKey, "sk-ant-raw-secret").unwrap();
        assert_eq!(
            secret_status(&cfg, F::AnthropicApiKey),
            SecretStatus::Invalid
        );
        assert_eq!(secret_status(&cfg, F::Backend), SecretStatus::Unset);

        for field in F::TEXT_FIELDS {
            assert!(matches!(field.kind(), FieldKind::Text | FieldKind::Secret));
            assert!(!field.key().is_empty() && !field.info().label.is_empty());
        }
    }
}
