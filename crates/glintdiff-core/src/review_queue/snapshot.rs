//! The Review Queue's last listings on disk, so Home shows rows before anything is
//! fetched.
//!
//! The file is state, not configuration: [`crate::config_paths::ConfigPaths::review_queue_file`]
//! names it, in the per-user state directory next to `recent.json`. It follows the rules of
//! [`crate::recent`]: a `version` field, written whole through a temporary file and a rename,
//! readable by its owner only, and read tolerantly: a file that is missing, too large, damaged
//! or of another version is an empty queue.
//!
//! Per (host, login) it keeps the involvement listing and each custom-search listing, with when
//! it was fetched, whether it was cut, and the enrichment its rows had. It never keeps tokens,
//! errors or local facts: those are fetched or looked up again. The pull request titles it
//! holds are what the host showed the account. Turning the queue off removes the file
//! ([`super::ReviewQueue::delete`]).

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::recent::write_owner_only;
use crate::review_queue::QueueItem;
use crate::review_queue::state::{Account, Listing, ReviewQueue};

/// The version of the file format. A file of another version is an empty queue.
const FILE_VERSION: u32 = 1;

/// A file larger than this was not written by GlintDiff and is not read. A full queue of a few
/// accounts and views is well below it.
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct StoredQueue {
    version: u32,
    accounts: Vec<StoredAccount>,
}

#[derive(Serialize, Deserialize)]
struct StoredAccount {
    host: String,
    login: String,
    involvement: Option<StoredListing>,
    searches: Vec<StoredSearch>,
}

#[derive(Serialize, Deserialize)]
struct StoredSearch {
    query: String,
    listing: StoredListing,
}

#[derive(Serialize, Deserialize)]
struct StoredListing {
    fetched_at: DateTime<Utc>,
    truncated: bool,
    items: Vec<QueueItem>,
}

impl StoredListing {
    fn of(listing: &Listing) -> Self {
        Self {
            fetched_at: listing.fetched_at,
            truncated: listing.truncated,
            items: listing.own_items(),
        }
    }

    fn into_listing(self) -> Listing {
        Listing::new(self.items, self.fetched_at, self.truncated)
    }
}

pub(super) fn load(file: &Path) -> ReviewQueue {
    let Ok(meta) = std::fs::metadata(file) else {
        return ReviewQueue::default();
    };
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return ReviewQueue::default();
    }
    let Ok(text) = std::fs::read_to_string(file) else {
        return ReviewQueue::default();
    };
    // The version is read first, so a file of another version is never read as this one.
    #[derive(Deserialize)]
    struct Version {
        version: u32,
    }
    match serde_json::from_str::<Version>(&text) {
        Ok(Version { version }) if version == FILE_VERSION => {}
        _ => return ReviewQueue::default(),
    }
    let Ok(stored) = serde_json::from_str::<StoredQueue>(&text) else {
        return ReviewQueue::default();
    };
    let mut queue = ReviewQueue::default();
    for stored in stored.accounts {
        if stored.host.is_empty()
            || stored.login.is_empty()
            || queue.accounts.iter().any(|a| a.is_on(&stored.host))
        {
            continue;
        }
        let mut account = Account::new(&stored.host, Some(stored.login));
        account.involvement = stored.involvement.map(StoredListing::into_listing);
        account.searches = stored
            .searches
            .into_iter()
            .map(|search| (search.query, search.listing.into_listing()))
            .collect::<BTreeMap<_, _>>();
        account.sync_involvement();
        queue.accounts.push(account);
    }
    queue
}

pub(super) fn save(queue: &ReviewQueue, file: &Path) -> Result<()> {
    let stored = StoredQueue {
        version: FILE_VERSION,
        accounts: queue
            .accounts
            .iter()
            .filter_map(|account| {
                Some(StoredAccount {
                    host: account.host.clone(),
                    login: account.login.clone()?,
                    involvement: account.involvement.as_ref().map(StoredListing::of),
                    searches: account
                        .searches
                        .iter()
                        .map(|(query, listing)| StoredSearch {
                            query: query.clone(),
                            listing: StoredListing::of(listing),
                        })
                        .collect(),
                })
            })
            .collect(),
    };
    let mut text = serde_json::to_string(&stored)?;
    text.push('\n');
    write_owner_only(file, &text)
}

pub(super) fn delete(file: &Path) -> Result<()> {
    match std::fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CoreError::Io(e)),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::TimeZone;

    use super::*;
    use crate::providers::error::{ProviderError, ProviderErrorKind};
    use crate::review_queue::query::ViewQuery;
    use crate::review_queue::run::tests::{enrichment, item};
    use crate::review_queue::run::{QueueEvent, QueuePart};
    use crate::review_queue::{Known, LocalFacts};

    fn at(minute: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 9, 10, 0, 0).unwrap() + chrono::TimeDelta::minutes(minute)
    }

    /// A queue with an involvement listing and a custom search on github.com, enriched, with
    /// local facts and an error.
    fn sample() -> ReviewQueue {
        let mut queue = ReviewQueue::default();
        let involvement = ViewQuery::parse("review-requested:@me").unwrap();
        let mine = ViewQuery::parse("author:@me").unwrap();
        queue
            .refresh_request(&involvement, at(0), Duration::from_secs(60), false)
            .unwrap();
        let request = queue
            .refresh_request(&mine, at(0), Duration::from_secs(60), true)
            .unwrap();
        let mut requested = item("github.com", "acme/app", 1);
        requested.involvement.review_requested = true;
        requested.title = "Fix the \"token\" refresh race".to_string();
        let events = [
            QueueEvent::Listed {
                host: "github.com".to_string(),
                login: "acme-reviewer".to_string(),
                search: None,
                items: vec![requested.clone()],
                truncated: true,
            },
            QueueEvent::Listed {
                host: "github.com".to_string(),
                login: "acme-reviewer".to_string(),
                search: Some("author:@me".to_string()),
                items: vec![
                    item("github.com", "acme/app", 1),
                    item("github.com", "acme/lib", 2),
                ],
                truncated: false,
            },
            QueueEvent::Enriched {
                host: "github.com".to_string(),
                updates: vec![(requested.node_id.clone(), enrichment(2))],
            },
            QueueEvent::Local {
                updates: vec![(
                    requested.key.clone(),
                    LocalFacts {
                        clone: Some("/repos/secret-clone".into()),
                        remote: Some("origin".to_string()),
                        repository: None,
                        reviewed_files: 1,
                        flagged_files: 0,
                        open_comments: 0,
                        unpublished_comments: 0,
                        last_opened_head: None,
                    },
                )],
            },
            QueueEvent::Failed {
                host: "github.com".to_string(),
                part: QueuePart::Enrich,
                error: ProviderError {
                    provider: "github".to_string(),
                    host: Some("github.com".to_string()),
                    kind: ProviderErrorKind::Unauthenticated,
                    retry_at: None,
                    message: "GitHub did not accept the token ghp_secret.".to_string(),
                },
            },
            QueueEvent::Finished,
        ];
        for event in events {
            queue.apply(request.seq, event, at(0));
        }
        queue
    }

    /// The accounts as they read back: no local facts, no errors, no attempts, nothing
    /// refreshing.
    fn as_kept(queue: &ReviewQueue) -> Vec<Account> {
        let mut accounts = queue.accounts.clone();
        for account in &mut accounts {
            account.error = None;
            account.refreshing = false;
            account.attempts = Default::default();
            let listings = account
                .involvement
                .iter_mut()
                .chain(account.searches.values_mut());
            for listing in listings {
                for row in &mut listing.rows {
                    row.local = Known::Unknown;
                }
            }
        }
        accounts
    }

    #[test]
    fn a_snapshot_round_trips_its_listings() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state").join("review_queue.json");
        let queue = sample();
        queue.save(&file).unwrap();
        let back = ReviewQueue::load(&file);
        assert_eq!(as_kept(&back), as_kept(&queue));
        // The enrichment is kept, and the search row still takes its flags from the
        // involvement listing.
        let account = &back.accounts[0];
        let involvement = account.involvement.as_ref().unwrap();
        assert_eq!(involvement.rows[0].item.threads, enrichment(2).threads);
        assert!(involvement.truncated);
        assert_eq!(involvement.fetched_at, at(0));
        assert!(
            account.searches["author:@me"].rows[0]
                .item
                .involvement
                .review_requested
        );
        assert!(
            !account.searches["author:@me"].rows[1]
                .item
                .involvement
                .review_requested
        );
        let status = &back.accounts(&ViewQuery::parse("in:queue").unwrap())[0];
        assert_eq!(status.error, None);
        assert!(!status.refreshing);
    }

    #[test]
    fn the_file_is_owner_only_and_holds_no_token_error_or_local_fact() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("review_queue.json");
        sample().save(&file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"version\":1"), "{text}");
        assert!(
            text.contains("Fix the \\\"token\\\" refresh race"),
            "{text}"
        );
        assert!(!text.contains("ghp_secret"), "{text}");
        assert!(!text.contains("did not accept"), "{text}");
        assert!(!text.contains("secret-clone"), "{text}");
        assert!(!text.contains("reviewed_files"), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // No temporary file is left next to it.
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(names.len(), 1);
    }

    #[test]
    fn a_damaged_or_other_version_file_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("review_queue.json");
        assert_eq!(ReviewQueue::load(&file), ReviewQueue::default());
        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(ReviewQueue::load(&file), ReviewQueue::default());
        sample().save(&file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, text.replace("\"version\":1", "\"version\":2")).unwrap();
        assert_eq!(ReviewQueue::load(&file), ReviewQueue::default());
        std::fs::write(&file, r#"{"version":1,"accounts":[{"host":7}]}"#).unwrap();
        assert_eq!(ReviewQueue::load(&file), ReviewQueue::default());
        std::fs::create_dir_all(dir.path().join("dir.json")).unwrap();
        assert_eq!(
            ReviewQueue::load(&dir.path().join("dir.json")),
            ReviewQueue::default()
        );
    }

    #[test]
    fn delete_removes_the_file_and_a_missing_file_is_no_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("review_queue.json");
        sample().save(&file).unwrap();
        assert!(file.exists());
        ReviewQueue::delete(&file).unwrap();
        assert!(!file.exists());
        ReviewQueue::delete(&file).unwrap();
    }

    #[test]
    fn load_deduplicates_hosts_case_insensitively() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("review_queue.json");
        let text = r#"{
            "version": 1,
            "accounts": [
                {"host": "github.com", "login": "acme-reviewer", "involvement": null, "searches": []},
                {"host": "GitHub.com", "login": "acme-reviewer", "involvement": null, "searches": []}
            ]
        }"#;
        std::fs::write(&file, text).unwrap();
        let loaded = ReviewQueue::load(&file);
        let view = ViewQuery::parse("review-requested:@me").unwrap();
        assert_eq!(loaded.accounts(&view).len(), 1);
    }
}
