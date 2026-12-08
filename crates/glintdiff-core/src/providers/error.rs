//! What a provider request failed with, beyond the sentence shown to the user.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The kind of a provider failure, so a caller can tell a rate limit from a signed-out
/// session without reading the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderErrorKind {
    /// The provider has no endpoint or credentials to be asked at all.
    NotConfigured,
    /// No login was found, or the host did not accept the one in use.
    Unauthenticated,
    /// The login is known, but it may not do this.
    Forbidden,
    /// The host has no such resource.
    NotFound,
    /// The host's request limit is used up.
    RateLimited,
    /// The host could not be reached, or answered something that is not its API.
    Unreachable,
    /// The provider cannot do this, by its nature or through the backend in use.
    Unsupported,
    /// Anything else.
    Other,
}

/// A provider failure with what kind it is. `message` is the complete sentence the user sees.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProviderError {
    /// "github", "github-mcp", "atlassian", …: what `provider_name()` returns.
    pub provider: String,
    /// The host the request went to, when it names one.
    pub host: Option<String>,
    pub kind: ProviderErrorKind,
    /// For [`ProviderErrorKind::RateLimited`]: when the host says requests are accepted again.
    pub retry_at: Option<DateTime<Utc>>,
    /// A complete sentence for the user: what went wrong and what to do.
    pub message: String,
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_error_reads_as_its_sentence() {
        let error = ProviderError {
            provider: "github".into(),
            host: Some("github.com".into()),
            kind: ProviderErrorKind::RateLimited,
            retry_at: DateTime::from_timestamp(1_800_000_000, 0),
            message: "GitHub's request limit is used up until 14:32.".into(),
        };
        assert_eq!(
            error.to_string(),
            "GitHub's request limit is used up until 14:32."
        );
    }

    #[test]
    fn a_provider_error_and_its_kind_survive_json() {
        let error = ProviderError {
            provider: "github-mcp".into(),
            host: None,
            kind: ProviderErrorKind::Unreachable,
            retry_at: None,
            message: "The server did not answer.".into(),
        };
        let json = serde_json::to_string(&error).unwrap();
        let back: ProviderError = serde_json::from_str(&json).unwrap();
        assert_eq!(back, error);
        let kind = serde_json::to_string(&ProviderErrorKind::NotFound).unwrap();
        assert_eq!(kind, "\"not_found\"");
        let back: ProviderErrorKind = serde_json::from_str(&kind).unwrap();
        assert_eq!(back, ProviderErrorKind::NotFound);
    }
}
