//! Error types for `glintdiff-core`.

use std::path::PathBuf;
use thiserror::Error;

/// Unified error type returned by `glintdiff-core` APIs.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("git error: {0}")]
    Git(String),

    #[error("invalid git reference '{0}'")]
    InvalidRef(String),

    #[error("repository has no working tree at {0}")]
    BareRepository(PathBuf),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("config error: {0}")]
    Config(String),

    #[error("file watcher error: {0}")]
    Watch(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("invalid operation: {0}")]
    InvalidOperation(String),

    #[error("HTTP error: {0}")]
    Http(String),

    #[error("MCP client error: {0}")]
    Mcp(String),

    #[error("provider error: {0}")]
    Provider(String),

    /// Autolink references could not be imported from GitHub. `reason` says what stands in
    /// the way and `cli_hint` what to do about it on the command line; a form that has its
    /// own way to add patterns shows the reason and its own advice.
    #[error("{reason}; {cli_hint}")]
    AutolinkImport { reason: String, cli_hint: String },

    /// Opening a pull request for review failed. The message is a complete sentence for the
    /// user: what went wrong and what to do about it.
    #[error("{0}")]
    PullRequest(String),
}

/// Convenience result alias for `glintdiff-core`.
pub type Result<T> = std::result::Result<T, CoreError>;
