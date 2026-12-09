//! Snoozing a pull request in the Review Queue: hiding its row from every view for a while,
//! on this machine only.
//!
//! A snooze ends one of two ways ([`SnoozeUntil`]): when the pull request changes (the
//! `updated_at` its host lists moves past the one the row had when it was snoozed), or at the
//! start of the next day where the reviewer is (local midnight, worked out when it is
//! snoozed). Nothing is written to a host, and nothing here asks one: a snooze is a choice
//! about what this queue shows.
//!
//! The snoozes are kept in their own small file,
//! [`crate::config_paths::ConfigPaths::review_queue_snooze_file`], next to the queue's
//! snapshot and with the same rules as [`crate::recent`]: a `version` field, written whole
//! through a temporary file and a rename, readable by its owner only, and read tolerantly: a
//! file that is missing, too large, damaged or of another version snoozes nothing. It holds
//! which pull requests are snoozed and until when, never a title or a token.
//!
//! The file is written only when a snooze is made, taken back or ended, and then by applying
//! what changed here to the file as it is at that moment ([`SnoozeChanges`]), so two
//! instances of GlintDiff that run at once keep each other's snoozes.
//!
//! [`super::ReviewQueue`] holds the snoozes and decides what they hide: every view leaves a
//! snoozed row out unless its query, or the filter over it, says `is:snoozed`.

use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::comment_time::Clock;
use crate::error::{CoreError, Result};
use crate::recent::write_owner_only;
use crate::review_queue::{QueueItem, QueueItemKey};

/// The version of the file format. A file of another version snoozes nothing.
const FILE_VERSION: u32 = 1;

/// A file larger than this was not written by GlintDiff and is not read.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// The most snoozes kept. A queue lists a few hundred pull requests at most, and the entry of
/// a pull request a listing fetched here stopped listing is dropped when the snoozes are kept
/// next.
pub const MAX_SNOOZES: usize = 2000;

/// How long a pull request stays snoozed, as the reviewer picks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnoozeUntil {
    /// Until its host lists it as updated after it was snoozed.
    Changed,
    /// Until the start of tomorrow, local time.
    Tomorrow,
}

/// When a snooze ends, as it is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnoozeEnd {
    /// When the pull request is listed as updated after `updated_at`, the time its row had
    /// when it was snoozed.
    Changed { updated_at: DateTime<Utc> },
    /// At `at`: the local midnight after it was snoozed.
    At { at: DateTime<Utc> },
}

/// One snoozed pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snooze {
    pub key: QueueItemKey,
    pub end: SnoozeEnd,
}

impl Snooze {
    /// Whether the snooze still hides `item` at `now`.
    pub fn holds(&self, item: &QueueItem, now: DateTime<Utc>) -> bool {
        match self.end {
            SnoozeEnd::Changed { updated_at } => item.updated_at <= updated_at,
            SnoozeEnd::At { at } => now < at,
        }
    }
}

/// The snoozed pull requests of the queue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snoozes {
    entries: Vec<Snooze>,
}

#[derive(Serialize, Deserialize)]
struct StoredSnoozes {
    version: u32,
    snoozes: Vec<Snooze>,
}

impl Snoozes {
    /// The snoozes kept in `file`, or none when it is missing, too large, damaged or of
    /// another version. An entry that names no pull request is skipped.
    pub fn load(file: &Path) -> Self {
        let Ok(meta) = std::fs::metadata(file) else {
            return Self::default();
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return Self::default();
        }
        let Ok(text) = std::fs::read_to_string(file) else {
            return Self::default();
        };
        // The version is read first, so a file of another version is never read as this one.
        #[derive(Deserialize)]
        struct Version {
            version: u32,
        }
        match serde_json::from_str::<Version>(&text) {
            Ok(Version { version }) if version == FILE_VERSION => {}
            _ => return Self::default(),
        }
        let Ok(stored) = serde_json::from_str::<StoredSnoozes>(&text) else {
            return Self::default();
        };
        let mut snoozes = Self::default();
        for snooze in stored.snoozes {
            let key = &snooze.key;
            if key.host.is_empty() || key.repo_path.is_empty() || key.number == 0 {
                continue;
            }
            if snoozes.entries.len() >= MAX_SNOOZES {
                break;
            }
            snoozes.insert(snooze);
        }
        snoozes
    }

    /// Keeps the snoozes in `file`, whole, through a temporary file and a rename.
    pub fn save(&self, file: &Path) -> Result<()> {
        let stored = StoredSnoozes {
            version: FILE_VERSION,
            snoozes: self.entries.clone(),
        };
        let mut text = serde_json::to_string(&stored)?;
        text.push('\n');
        write_owner_only(file, &text)
    }

    /// Removes the file: for turning the queue off. No file is no error.
    pub fn delete(file: &Path) -> Result<()> {
        match std::fs::remove_file(file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(CoreError::Io(e)),
        }
    }

    /// The snooze of `key`, whether or not it still holds.
    pub fn get(&self, key: &QueueItemKey) -> Option<&Snooze> {
        self.entries.iter().find(|s| same_pull_request(&s.key, key))
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Snooze> {
        self.entries.iter()
    }

    /// Snoozes `item` until `until`, worked out from `clock`. A snooze it had is replaced.
    pub(super) fn snooze(&mut self, item: &QueueItem, until: SnoozeUntil, clock: &Clock) {
        let end = match until {
            SnoozeUntil::Changed => SnoozeEnd::Changed {
                updated_at: item.updated_at,
            },
            SnoozeUntil::Tomorrow => SnoozeEnd::At {
                at: clock.next_midnight(),
            },
        };
        self.insert(Snooze {
            key: item.key.clone(),
            end,
        });
    }

    fn insert(&mut self, snooze: Snooze) {
        self.remove(&snooze.key);
        self.entries.push(snooze);
        if self.entries.len() > MAX_SNOOZES {
            self.entries.remove(0);
        }
    }

    /// Takes the snooze of `key` away. Returns whether it had one.
    pub(super) fn remove(&mut self, key: &QueueItemKey) -> bool {
        let before = self.entries.len();
        self.entries.retain(|s| !same_pull_request(&s.key, key));
        self.entries.len() != before
    }

    /// Applies `changes` to these snoozes in place.
    pub(super) fn apply(&mut self, changes: &SnoozeChanges) {
        for (key, snooze) in &changes.changes {
            match snooze {
                Some(snooze) => self.insert(snooze.clone()),
                None => {
                    self.remove(key);
                }
            }
        }
    }

    /// Keeps the entries `keep` says yes to. Returns whether any went.
    pub(super) fn retain(&mut self, keep: impl FnMut(&Snooze) -> bool) -> bool {
        let before = self.entries.len();
        self.entries.retain(keep);
        self.entries.len() != before
    }
}

/// What this process changed about the snoozes since it last kept them. Kept by applying them
/// to the file as it is at that moment ([`Self::save`]), never by writing what this process
/// holds: two instances of GlintDiff that run at once each keep their own snoozes, and neither
/// takes back one the other made.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnoozeChanges {
    /// Per pull request, its snooze as it is now, or `None` where it ended: in the order made,
    /// the last one of a pull request only.
    changes: Vec<(QueueItemKey, Option<Snooze>)>,
}

impl SnoozeChanges {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Records that the snooze of `key` is now `snooze`, or ended.
    pub(super) fn record(&mut self, key: &QueueItemKey, snooze: Option<Snooze>) {
        self.changes.retain(|(k, _)| !same_pull_request(k, key));
        self.changes.push((key.clone(), snooze));
    }

    /// Puts `earlier` changes, which could not be kept, before these.
    pub(super) fn after(&mut self, earlier: SnoozeChanges) {
        let later = std::mem::replace(&mut self.changes, earlier.changes);
        for (key, snooze) in later {
            self.record(&key, snooze);
        }
    }

    /// Reads the snoozes kept in `file`, applies these changes to them, drops those whose
    /// time has come at `now`, and writes the result back. Returns the snoozes written: those
    /// of this process together with those another one kept meanwhile.
    pub fn save(&self, file: &Path, now: DateTime<Utc>) -> Result<Snoozes> {
        let mut snoozes = Snoozes::load(file);
        snoozes.apply(self);
        snoozes.retain(|snooze| !matches!(snooze.end, SnoozeEnd::At { at } if at <= now));
        snoozes.save(file)?;
        Ok(snoozes)
    }
}

/// Whether two keys name the same pull request: host and repository names are the same in
/// any case.
pub(super) fn same_pull_request(a: &QueueItemKey, b: &QueueItemKey) -> bool {
    a.number == b.number
        && a.repo_path.eq_ignore_ascii_case(&b.repo_path)
        && a.host.eq_ignore_ascii_case(&b.host)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::review_queue::run::tests::item;

    fn at(hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 9, hour, minute, 0).unwrap()
    }

    fn snoozed() -> Snoozes {
        let clock = Clock::fixed(at(15, 0));
        let mut snoozes = Snoozes::default();
        snoozes.snooze(
            &item("github.com", "acme/app", 1),
            SnoozeUntil::Changed,
            &clock,
        );
        snoozes.snooze(
            &item("github.com", "acme/app", 2),
            SnoozeUntil::Tomorrow,
            &clock,
        );
        snoozes
    }

    #[test]
    fn a_snooze_ends_when_the_pull_request_changes_or_at_local_midnight() {
        let clock = Clock::fixed(at(15, 0));
        let snoozes = snoozed();
        let mut changed = item("github.com", "acme/app", 1);
        let snooze = snoozes.get(&changed.key).unwrap();
        assert!(snooze.holds(&changed, at(23, 0)));
        // Days later it still holds, as long as nothing changed.
        assert!(snooze.holds(&changed, at(15, 0) + chrono::Duration::days(9)));
        changed.updated_at += chrono::Duration::seconds(1);
        assert!(!snooze.holds(&changed, at(15, 0)));

        let tomorrow = item("github.com", "acme/app", 2);
        let snooze = snoozes.get(&tomorrow.key).unwrap();
        assert_eq!(
            snooze.end,
            SnoozeEnd::At {
                at: Utc.with_ymd_and_hms(2026, 12, 10, 0, 0, 0).unwrap()
            }
        );
        assert!(snooze.holds(&tomorrow, at(23, 59)));
        assert!(!snooze.holds(&tomorrow, clock.next_midnight()));

        // Local midnight is the clock's: two hours east, the day ends two hours sooner.
        let east = Clock::Fixed {
            now: at(15, 0),
            offset: chrono::FixedOffset::east_opt(2 * 3600).unwrap(),
        };
        let mut snoozes = Snoozes::default();
        snoozes.snooze(&tomorrow, SnoozeUntil::Tomorrow, &east);
        assert_eq!(
            snoozes.get(&tomorrow.key).unwrap().end,
            SnoozeEnd::At { at: at(22, 0) }
        );
    }

    #[test]
    fn a_key_is_snoozed_once_and_its_host_in_any_case() {
        let mut snoozes = snoozed();
        let mut upper = item("GitHub.com", "acme/app", 1);
        upper.updated_at += chrono::Duration::hours(1);
        snoozes.snooze(&upper, SnoozeUntil::Changed, &Clock::fixed(at(16, 0)));
        assert_eq!(snoozes.len(), 2);
        assert!(snoozes.remove(&item("github.com", "acme/app", 1).key));
        assert!(!snoozes.remove(&item("github.com", "acme/app", 1).key));
        assert_eq!(snoozes.len(), 1);
    }

    #[test]
    fn the_file_round_trips_and_is_readable_by_its_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state").join("review_queue_snoozed.json");
        let snoozes = snoozed();
        snoozes.save(&file).unwrap();
        assert_eq!(Snoozes::load(&file), snoozes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Which pull request and until when: never a title.
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"version\":1"), "{text}");
        assert!(!text.contains("title"), "{text}");
        // Nothing is left behind but the file.
        let names: Vec<_> = std::fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");

        Snoozes::delete(&file).unwrap();
        assert!(!file.exists());
        Snoozes::delete(&file).unwrap();
        assert_eq!(Snoozes::load(&file), Snoozes::default());
    }

    #[test]
    fn changes_are_applied_to_the_file_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("review_queue_snoozed.json");
        let clock = Clock::fixed(at(15, 0));
        // Kept by another instance: 1 until it changes, 2 until tomorrow.
        snoozed().save(&file).unwrap();

        let mut changes = SnoozeChanges::default();
        assert!(changes.is_empty());
        let three = item("github.com", "acme/app", 3);
        let mut mine = Snoozes::default();
        mine.snooze(&three, SnoozeUntil::Changed, &clock);
        changes.record(&three.key, mine.get(&three.key).cloned());
        changes.record(&item("GitHub.com", "acme/app", 1).key, None);
        let kept = changes.save(&file, at(16, 0)).unwrap();
        assert_eq!(kept, Snoozes::load(&file));
        let numbers: Vec<u64> = kept.iter().map(|s| s.key.number).collect();
        assert_eq!(numbers, [2, 3]);

        // A snooze whose time has come is left out when the file is written next.
        let mut later = SnoozeChanges::default();
        later.record(&three.key, None);
        let kept = later.save(&file, clock.next_midnight()).unwrap();
        assert!(kept.is_empty(), "{kept:?}");

        // Changes that could not be kept go before those made since.
        let mut since = SnoozeChanges::default();
        since.record(&three.key, mine.get(&three.key).cloned());
        let mut earlier = SnoozeChanges::default();
        earlier.record(&three.key, None);
        since.after(earlier);
        let kept = since.save(&file, at(16, 0)).unwrap();
        assert!(kept.get(&three.key).is_some());
    }

    #[test]
    fn a_damaged_or_foreign_file_snoozes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("review_queue_snoozed.json");
        for text in [
            "",
            "not json",
            "{\"version\":1,\"snoozes\":[{\"key\":",
            "{\"version\":2,\"snoozes\":[]}",
            "{\"snoozes\":[]}",
            "{\"version\":1,\"snoozes\":[{\"key\":{\"host\":\"github.com\",\"repo_path\":\
             \"acme/app\",\"number\":1},\"end\":{\"sometime\":{}}}]}",
            "[1, 2, 3]",
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(Snoozes::load(&file), Snoozes::default(), "{text}");
        }
        // An entry that names no pull request is skipped; the rest are read.
        std::fs::write(
            &file,
            "{\"version\":1,\"snoozes\":[\
             {\"key\":{\"host\":\"\",\"repo_path\":\"acme/app\",\"number\":1},\
              \"end\":{\"at\":{\"at\":\"2026-12-10T00:00:00Z\"}}},\
             {\"key\":{\"host\":\"github.com\",\"repo_path\":\"acme/app\",\"number\":2},\
              \"end\":{\"at\":{\"at\":\"2026-12-10T00:00:00Z\"}}}]}",
        )
        .unwrap();
        let loaded = Snoozes::load(&file);
        assert_eq!(loaded.len(), 1);
        assert!(loaded.get(&item("github.com", "acme/app", 2).key).is_some());

        // A directory, or a file far too large, is not read.
        assert_eq!(Snoozes::load(dir.path()), Snoozes::default());
        let large = "x".repeat(usize::try_from(MAX_FILE_BYTES).unwrap() + 1);
        std::fs::write(&file, large).unwrap();
        assert_eq!(Snoozes::load(&file), Snoozes::default());
    }

    #[test]
    fn snoozes_match_host_and_repo_path_case_insensitively() {
        let snoozes = snoozed();
        let mixed = item("GitHub.COM", "Acme/App", 1).key;
        assert!(snoozes.get(&mixed).is_some());
        let mut copy = snoozes.clone();
        assert!(copy.remove(&mixed));
        assert!(copy.get(&item("github.com", "acme/app", 1).key).is_none());
    }
}
