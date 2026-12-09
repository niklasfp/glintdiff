//! The views a queue starts with, and the shape a configured view has in `config.toml`.

use serde::{Deserialize, Serialize};

/// A saved view: a name the tabs show and the query its rows are filtered by.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueView {
    pub name: String,
    pub query: String,
}

/// The six views both apps show when `config.toml` configures none. *Snoozed* lists the pull
/// requests snoozed here, from every listing the queue holds, and asks no host.
pub fn builtin_views() -> Vec<QueueView> {
    [
        ("Needs review", "review-requested:@me"),
        ("Re-review", "re-review:yes"),
        ("No open threads", "review-requested:@me threads:resolved"),
        ("Has local drafts", "in:queue local:drafts"),
        ("Mine", "author:@me"),
        ("Snoozed", "is:snoozed"),
    ]
    .into_iter()
    .map(|(name, query)| QueueView {
        name: name.to_string(),
        query: query.to_string(),
    })
    .collect()
}
