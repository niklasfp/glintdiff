//! The host-scoped provider a Review Queue is filled from.
//!
//! A queue belongs to one host and one account. Listing is cheap and bounded, and the facts
//! that cost a second request (`threads`, `ci`) arrive through [`ReviewQueueProvider::enrich`]
//! as a fact that is [`Known`] or [`Unknown`] per id.

use crate::error::{CoreError, Result};
use crate::providers::error::{ProviderError, ProviderErrorKind};
use crate::review_queue::QueueItemKey;
use crate::review_queue::detail::PullRequestDetail;
use crate::review_queue::query::HostSearch;
use crate::review_queue::{CiRollup, Known, QueueItem, ThreadCount};

/// What a view asks its host for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueueSearch {
    /// Open pull requests with a review requested of the viewer.
    ReviewRequested,
    /// Open pull requests the viewer reviewed.
    Reviewed,
    /// A custom-search view's own host terms.
    Custom(HostSearch),
}

/// The rows of one listing, with only the cheap fields filled in.
#[derive(Clone, Debug, PartialEq)]
pub struct QueueListing {
    pub items: Vec<QueueItem>,
    /// Whether the host had more rows than the cap allowed.
    pub truncated: bool,
}

/// The facts that cost a second request, per pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueEnrichment {
    pub threads: Known<ThreadCount>,
    pub ci: Known<CiRollup>,
}

pub trait ReviewQueueProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;

    fn host(&self) -> &str;

    /// The login the credentials belong to.
    fn viewer(&self) -> Result<String>;

    /// At most `cap` open pull requests for `search`, listed with the cheap fields only:
    /// `threads` and `ci` come back `Unknown`.
    fn list(&self, search: &QueueSearch, cap: usize) -> Result<QueueListing>;

    /// Thread counts and CI for the given `node_id`s. An id that is missing from the answer
    /// stays unknown.
    fn enrich(&self, node_ids: &[String]) -> Result<Vec<(String, QueueEnrichment)>>;

    /// The details of one listed pull request (`node_id` is the listing's id for it), read
    /// from the host alone. A provider that cannot read them says so.
    fn detail(&self, key: &QueueItemKey, node_id: &str) -> Result<PullRequestDetail> {
        let _ = (key, node_id);
        Err(CoreError::ProviderRequest(ProviderError {
            provider: self.provider_name().to_string(),
            host: Some(self.host().to_string()),
            kind: ProviderErrorKind::Unsupported,
            retry_at: None,
            message: format!(
                "The details of a pull request cannot be read from {} here.",
                self.host()
            ),
        }))
    }
}
