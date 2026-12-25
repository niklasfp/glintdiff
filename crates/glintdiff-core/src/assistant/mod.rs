//! Review assistant: pluggable model backends, a review-scoped tool surface, and the
//! conversation loop shared by the TUI, GUI, and CLI.
//!
//! The assistant inspects code and review state only. It never modifies files, stages changes,
//! resolves comments, or publishes anything to a PR host; comments it suggests stay drafts until
//! the reviewer accepts them.

pub mod acp;
pub(crate) mod agent_process;
pub mod answer;
pub mod anthropic;
pub mod backend;
pub mod chat;
pub mod claude_code;
pub mod code_mode;
pub mod message;
pub mod openai;
pub(crate) mod opencode;
pub mod panel;
mod patch_text;
pub mod permission_change;
pub mod permission_request;
pub(crate) mod private_dir;
pub mod runner;
pub mod session;
mod sse;
#[doc(hidden)]
pub mod testing;
pub(crate) mod tool_risk;
pub mod tools;

pub use backend::{AssistantBackend, BackendEvent, TurnRequest, build_backend};
pub use chat::{
    AssistantChat, ChatEntry, Citation, PromptContext, QuickAction, ToolStatus, extract_citations,
};
pub use message::{AssistantError, ChatMessage, ContentPart, Role, StopReason, TurnOutput, Usage};
pub use runner::{AssistantRunner, RunnerUpdate, TurnLaunch, mcp_server_command};
pub use session::{
    ASSISTANT_AUTHOR, AssistantEvent, SYSTEM_PROMPT, TurnSummary, load_history, persist_message,
    run_configured_turn, run_turn,
};
pub use tools::{
    ReviewTools, ToolSettings, ToolSpec, describe_tool_call, review_tool_specs,
    review_tool_specs_for,
};
