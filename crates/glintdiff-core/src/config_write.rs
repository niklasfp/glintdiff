//! Writing settings: the one way `config.toml` is changed, for both apps.
//!
//! A write is a set of changes ([`ConfigChanges`]), never a whole configuration. It is made to
//! the file as it is on disk at that moment, under a lock two running GlintDiffs share
//! ([`ConfigPaths::write`]), so a setting that was changed in another window, in the terminal
//! app or by hand meanwhile is kept. Only the text of the keys a change is about is replaced
//! ([`crate::config_edit`]); comments, order, blank lines, unknown keys, line endings, a
//! byte-order mark and a missing line ending at the end stay byte for byte.
//!
//! - A setting put back to its default loses its key, whether by a reset or because the
//!   default was chosen. A key the user wrote with the default value stays for as long as that
//!   setting is not changed.
//! - A file that cannot be read is never written. The sentence says where in the file the
//!   problem is and never quotes it, because a line of it can hold what is not for a screen.
//! - A file that is a symbolic link stays one: what it leads to is replaced. The new file has
//!   the old one's permissions, and one that was not there before is its owner's alone: an MCP
//!   server's `env` can hold a token. A read-only file is refused.
//! - Problems in other settings of the file do not block a write; a change that would make one
//!   is refused.
//! - An MCP server with a login the change was not made from, because another app or an editor
//!   wrote it meanwhile, is not replaced: whoever asked for the change is told first.
//!
//! [`ConfigWriter`] makes the writes of a running app in order, on a thread of its own, and
//! [`crate::config_unsaved`] keeps the changes that could not be written.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use toml::Table;

use crate::config::{AppConfig, blocks_settings_save};
use crate::config_edit::{
    Edit, EditError, Step, Together, apply, apply_values, differences, same, same_table, value_at,
};
use crate::config_paths::{ConfigPaths, NO_FILE, SavedConfig};
use crate::error::{CoreError, Result};

/// A change of some settings: what to write to `config.toml` and nothing else.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigChanges {
    edits: Vec<Edit>,
}

impl ConfigChanges {
    /// What makes `before` into `after`. A setting that is at its default in `after` is a key
    /// to remove.
    pub fn between(before: &AppConfig, after: &AppConfig) -> Self {
        Self {
            edits: differences(&[], &said(before), &said(after), &changes_whole),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }

    /// Whether `file` has another value for one of the settings than `known`, which these
    /// changes were made from, and not the one they give it. A list is changed by its entries,
    /// so what somebody else did to it is not in the way.
    pub fn is_overtaken(&self, known: &AppConfig, file: &AppConfig) -> bool {
        self.not_overtaken(known, file) != *self
    }

    /// These changes without the ones for which [`Self::is_overtaken`] holds.
    pub fn not_overtaken(&self, known: &AppConfig, file: &AppConfig) -> ConfigChanges {
        let (known, file) = (said(known), said(file));
        let mut wanted = known.clone();
        apply_values(&mut wanted, &self.edits);
        let agree =
            |a: &Table, b: &Table, path: &[Step]| match (value_at(a, path), value_at(b, path)) {
                (Some(a), Some(b)) => same(a, b),
                (a, b) => a.is_none() && b.is_none(),
            };
        let mut edits = self.edits.clone();
        edits.retain(|edit| {
            let path = edit.path();
            matches!(edit, Edit::List { .. })
                || agree(&file, &known, path)
                || agree(&file, &wanted, path)
        });
        ConfigChanges { edits }
    }

    /// Adds what was changed after this.
    pub fn then(&mut self, later: ConfigChanges) {
        self.edits.extend(later.edits);
    }

    /// Whether both say something about the same setting.
    pub fn meets(&self, other: &ConfigChanges) -> bool {
        self.edits.iter().any(|a| {
            other
                .edits
                .iter()
                .any(|b| a.path().starts_with(b.path()) || b.path().starts_with(a.path()))
        })
    }

    /// Whether some of this is about a setting in the section `name` of the file.
    pub(crate) fn is_about(&self, name: &str) -> bool {
        let in_it =
            |edit: &Edit| matches!(edit.path().first(), Some(Step::Key(key)) if key == name);
        self.edits.iter().any(in_it)
    }

    /// What is left of this once `later`, which was made after it, is in a file that said
    /// `file`: the settings `later` is not about, and of a list both change what this does to it
    /// besides.
    pub fn left_after(&self, later: &ConfigChanges, file: &AppConfig) -> ConfigChanges {
        let mut with = said(file);
        let mut both = with.clone();
        apply_values(&mut with, &later.edits);
        apply_values(&mut both, &self.edits);
        apply_values(&mut both, &later.edits);
        let list = |table: &Table, path: &[Step]| {
            let list = value_at(table, path).and_then(toml::Value::as_array);
            list.cloned().unwrap_or_default()
        };
        let edits = self.edits.iter().filter_map(|edit| match edit {
            edit if !later.covers(edit) => Some(edit.clone()),
            Edit::List { path, .. } => {
                let (before, after) = (list(&with, path), list(&both, path));
                (before != after).then(|| Edit::List {
                    path: path.clone(),
                    before,
                    after,
                })
            }
            _ => None,
        });
        ConfigChanges {
            edits: edits.collect(),
        }
    }

    /// Adds what was changed after this and is not in the file either.
    pub(crate) fn go_on_with(&mut self, later: ConfigChanges) {
        // A list and an entry are changed from what they were before.
        self.edits.retain(|edit| {
            matches!(edit, Edit::List { .. } | Edit::Entry { .. }) || !later.covers(edit)
        });
        self.then(later);
    }

    /// Whether this says all there is to say about the setting of `edit`.
    fn covers(&self, edit: &Edit) -> bool {
        let edits = self.edits.iter();
        edits
            .map(Edit::path)
            .any(|path| edit.path().starts_with(path))
    }

    /// `config` with these changes made to it, for the settings an app runs with.
    pub fn applied_to(&self, config: &AppConfig) -> Result<AppConfig> {
        let mut table = as_table(config);
        apply_values(&mut table, &self.edits);
        let mut applied: AppConfig = table
            .try_into()
            .map_err(|e: toml::de::Error| CoreError::Config(problem_text("", &e)))?;
        // No setting, so the table does not have it.
        applied.issue_links.unread = config.issue_links.unread;
        Ok(applied)
    }
}

/// A server is what it is started with, or where it is. What it is given (its environment, its
/// headers, the name of its token) is for that one alone: never the environment of one app's
/// command with the command of another, nor a login at an address it is not for.
const SERVER: Together = Together {
    is: &["transport", "command", "args", "url"],
    with: &["bearer_token_env", "env", "headers"],
};

/// The settings a user writes as one thing. One that is gone from the file by now is written
/// whole, and one that is removed goes with the keys this version does not know.
fn changes_whole(path: &[Step]) -> Option<Together> {
    let keys: Vec<&str> = path
        .iter()
        .filter_map(|step| match step {
            Step::Key(key) => Some(key.as_str()),
            Step::Index(_) => None,
        })
        .collect();
    match keys.as_slice() {
        ["mcp_servers", _] => Some(SERVER),
        ["themes", _] | ["ui", "theme_overrides"] => Some(Together::default()),
        _ => None,
    }
}

fn as_table(config: &AppConfig) -> Table {
    // Through text: a number is then the one that is written, not the nearest wider float.
    toml::to_string(config)
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default()
}

/// Every default. A section that is left out of a file while all of it is at its default is
/// here too, or a change of one of its keys would write the others with it.
fn defaults() -> Table {
    let config = AppConfig::default();
    let mut table = as_table(&config);
    for (name, section) in [
        ("issue_links", Table::try_from(&config.issue_links)),
        ("review_queue", Table::try_from(&config.review_queue)),
        ("updates", Table::try_from(&config.updates)),
    ] {
        if let Ok(section) = section {
            table.insert(name.to_string(), toml::Value::Table(section));
        }
    }
    table
}

/// What a configuration says beyond the defaults.
fn said(config: &AppConfig) -> Table {
    fn prune(table: &mut Table, defaults: Option<&Table>) {
        table.retain(|key, value| {
            let default = defaults.and_then(|defaults| defaults.get(key));
            match value {
                toml::Value::Table(inner) => {
                    prune(inner, default.and_then(toml::Value::as_table));
                    !inner.is_empty()
                }
                toml::Value::Array(list) if list.is_empty() => false,
                value => default != Some(value),
            }
        });
    }
    let mut table = as_table(config);
    prune(&mut table, Some(&defaults()));
    table
}

/// A write that succeeded.
#[derive(Clone, Debug, PartialEq)]
pub struct WrittenConfig {
    pub saved: SavedConfig,
    /// The settings as the file has them now, with what others changed meanwhile.
    pub config: AppConfig,
}

impl ConfigPaths {
    /// Writes `changes` to the settings file as it is now. See the module documentation for
    /// what stays as it is.
    ///
    /// The old macOS file is never written: the first write copies its text, comments and all,
    /// to the new place and changes it there.
    pub fn write(&self, changes: &ConfigChanges) -> Result<WrittenConfig> {
        self.write_with(|_| Some(changes.clone()))?
            .ok_or_else(|| CoreError::Config("nothing to write".to_string()))
    }

    /// The settings as the file has them now; `None` while there is no file. A file that
    /// cannot be read is refused with the sentence a write would give.
    pub fn read(&self) -> Result<Option<AppConfig>> {
        let path = self
            .file()
            .ok_or_else(|| CoreError::Config(NO_FILE.to_string()))?;
        let now = self.on_disk(&crate::code_mode_trust::listed_key(path), path)?;
        Ok((now.target.is_some() || now.moved).then_some(now.config))
    }

    /// Changes the settings as the file has them now, for a change that depends on them.
    /// `change` is called once, while no other GlintDiff writes; it gives `false` when there
    /// is nothing to write, and then the answer is `None`.
    pub fn update(
        &self,
        change: impl FnOnce(&mut AppConfig) -> bool,
    ) -> Result<Option<WrittenConfig>> {
        self.write_with(|now| {
            let mut after = now.clone();
            change(&mut after).then(|| ConfigChanges::between(now, &after))
        })
    }

    /// Makes the settings file say what `config` says.
    pub(crate) fn write_all(&self, config: &AppConfig) -> Result<WrittenConfig> {
        self.write_with(|now| Some(ConfigChanges::between(now, config)))?
            .ok_or_else(|| CoreError::Config("nothing to write".to_string()))
    }

    /// Writes what `changes` makes of the settings as the file has them. A panic on the way is
    /// an error like any other, or one change could keep every later one from being written.
    pub(crate) fn write_with(
        &self,
        changes: impl FnOnce(&AppConfig) -> Option<ConfigChanges>,
    ) -> Result<Option<WrittenConfig>> {
        // Nothing of the attempt is used after a panic: the lock and the temporary file are let
        // go of as they are dropped, and the settings file is replaced in one step.
        catch_unwind(AssertUnwindSafe(|| self.write_in_place(changes))).unwrap_or_else(|_| {
            Err(CoreError::Config(
                "GlintDiff could not make this change".to_string(),
            ))
        })
    }

    fn write_in_place(
        &self,
        changes: impl FnOnce(&AppConfig) -> Option<ConfigChanges>,
    ) -> Result<Option<WrittenConfig>> {
        let path = self
            .file()
            .ok_or_else(|| CoreError::Config(NO_FILE.to_string()))?;
        let cannot_write = |io: std::io::Error| {
            // The system's message alone does not say which file it is about.
            CoreError::Config(format!("cannot write {}: {io}", self.display(path)))
        };
        // A link stays a link: its target is what is replaced.
        let target = crate::code_mode_trust::listed_key(path);
        let mut wanted = Some(changes);
        let mut made = ConfigChanges::default();
        let dir = target.parent().filter(|dir| !dir.as_os_str().is_empty());
        if let Some(dir) = dir.filter(|dir| !dir.is_dir()) {
            // No folder is made for a change that is refused.
            let now = self.on_disk(&target, path)?;
            match wanted.take().and_then(|wanted| wanted(&now.config)) {
                Some(changes) => made = changes,
                None => return Ok(None),
            }
            self.change(&now, &made)?;
            std::fs::create_dir_all(dir).map_err(cannot_write)?;
        }
        let lock = FileLock::take(&target, LOCK_WAIT).map_err(|e| match e {
            LockError::Busy => CoreError::Config(
                "another GlintDiff is saving settings and did not finish. Try again".to_string(),
            ),
            LockError::Io(io) => cannot_write(io),
        })?;

        lock.clear_left_behind(&target);

        // An editor takes no lock. A file that changes under the write is read again.
        for _ in 0..MAX_ROUNDS {
            let now = self.on_disk(&target, path)?;
            if let Some(wanted) = wanted.take() {
                match wanted(&now.config) {
                    Some(changes) => made = changes,
                    None => return Ok(None),
                }
            }
            let (written, config) = self.change(&now, &made)?;
            if now.target.as_deref() != Some(written.as_str()) {
                let like = refuse_read_only(&target).map_err(cannot_write)?;
                let temp =
                    TempFile::write(&target, &written, like.as_ref()).map_err(cannot_write)?;
                if read_text(&target).ok() != Some(now.target) {
                    continue;
                }
                temp.replace(&target).map_err(cannot_write)?;
            }
            return Ok(Some(WrittenConfig {
                saved: SavedConfig::new(
                    path.to_path_buf(),
                    self.display(path),
                    now.moved.then(|| self.display(&now.source)),
                ),
                config,
            }));
        }
        Err(CoreError::Config(format!(
            "{} keeps changing while it is saved. Try again",
            self.display(path)
        )))
    }

    /// What the settings are changed from now: the file, or the old macOS file while that is the
    /// one being read.
    fn on_disk(&self, target: &Path, path: &Path) -> Result<OnDisk> {
        let old = self.old_file_in_use();
        let source = old.unwrap_or(path).to_path_buf();
        let there = read_text(target).map_err(|io| self.cannot_read(path, &io))?;
        let text = match (&there, old) {
            (Some(text), _) => text.clone(),
            (None, Some(old)) => read_text(old)
                .map_err(|io| self.cannot_read(old, &io))?
                .unwrap_or_default(),
            (None, None) => String::new(),
        };
        let config = parse(&text).map_err(|problem| self.not_settings(&source, &problem))?;
        Ok(OnDisk {
            target: there,
            moved: old.is_some(),
            source,
            text,
            config,
        })
    }

    /// The text of the file with `changes` made to it, and what it says then.
    fn change(&self, now: &OnDisk, changes: &ConfigChanges) -> Result<(String, AppConfig)> {
        let written = apply(&now.text, &changes.edits).map_err(|e| match e {
            EditError::NotToml => self.not_settings(&now.source, "it is not valid TOML"),
            EditError::Layout => CoreError::Config(format!(
                "{} writes this setting in a way that cannot be changed in place. Change it in \
                 the file",
                self.display(&now.source)
            )),
            EditError::Unseen => CoreError::Config(format!(
                "{} has another MCP server there by now, with a login of its own, which this \
                 would remove",
                self.display(&now.source)
            )),
        })?;
        let config = parse(&written).map_err(|problem| {
            CoreError::Config(format!(
                "the change does not fit what {} says ({problem})",
                self.display(&now.source)
            ))
        })?;
        refuse_new_problems(&now.config, &config)?;
        Ok((written, config))
    }

    fn cannot_read(&self, file: &Path, io: &std::io::Error) -> CoreError {
        let reason = if io.kind() == std::io::ErrorKind::InvalidData {
            "it is not text in UTF-8".to_string()
        } else {
            io.to_string()
        };
        self.not_settings(file, &reason)
    }

    fn not_settings(&self, file: &Path, problem: &str) -> CoreError {
        CoreError::Config(format!(
            "{} cannot be read, so it is left as it is ({problem}). Correct the file, then try \
             again",
            self.display(file)
        ))
    }
}

/// The settings as they are on disk.
struct OnDisk {
    /// The text of the file to write; `None` while there is none.
    target: Option<String>,
    /// The file `text` is from, and whether that is the old macOS file.
    source: PathBuf,
    moved: bool,
    text: String,
    config: AppConfig,
}

/// Why a write failed, as part of a sentence of the caller's: without the word for the kind of
/// error in front and without a full stop behind.
pub fn reason(error: &CoreError) -> String {
    match error {
        CoreError::Config(reason) => reason.clone(),
        other => other.to_string(),
    }
}

/// Turns the Review Queue on in the settings file and changes nothing else in it. `Err` is the
/// sentence for the user; the queue then stays off.
pub fn turn_review_queue_on(paths: &ConfigPaths) -> std::result::Result<WrittenConfig, String> {
    paths
        .update(|config| {
            config.review_queue.enabled = true;
            true
        })
        .and_then(|written| {
            written.ok_or_else(|| CoreError::Config("nothing to write".to_string()))
        })
        .map_err(|e| format!("The Review Queue stays off: {}.", reason(&e)))
}

/// How often a write starts over because the file changed under it.
const MAX_ROUNDS: usize = 5;

fn read_text(file: &Path) -> std::io::Result<Option<String>> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Reads settings from the text of a file, or says what is wrong with it.
pub(crate) fn parse(text: &str) -> std::result::Result<AppConfig, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    toml::from_str(text).map_err(|e| problem_text(text, &e))
}

/// Where a problem is and what kind it is, without a word of what the file says there: it
/// could be a token somebody pasted into the wrong place.
fn problem_text(text: &str, error: &toml::de::Error) -> String {
    let message = without_values(error.message());
    match error.span() {
        Some(span) if !text.is_empty() => {
            let before = &text[..text.floor_char_boundary(span.start.min(text.len()))];
            let line = before.matches('\n').count() + 1;
            format!("line {line}: {message}")
        }
        _ => message,
    }
}

fn without_values(message: &str) -> String {
    let mut out = String::new();
    let mut rest = message;
    // `invalid type: string "…"`, `invalid value: string "…"`: a value is quoted with its
    // quotes escaped.
    while let Some(at) = rest.find("string \"") {
        let from = at + "string \"".len();
        out.push_str(&rest[..at]);
        out.push_str("text");
        let mut escaped = false;
        let end = rest[from..].char_indices().find_map(|(i, c)| {
            let ends = c == '"' && !escaped;
            escaped = c == '\\' && !escaped;
            ends.then_some(from + i + 1)
        });
        rest = end.map_or("", |end| &rest[end..]);
    }
    out.push_str(rest);
    // "unknown variant `…`, expected …"
    if let Some(at) = out.find("unknown variant `")
        && let Some(end) = out.rfind("`, expected")
    {
        out.replace_range(at..end + 1, "unknown value");
    }
    out.lines().next().unwrap_or_default().to_string()
}

fn refuse_new_problems(before: &AppConfig, after: &AppConfig) -> Result<()> {
    let known = before.validate(None);
    let new = after
        .validate(None)
        .into_iter()
        .find(|issue| blocks_settings_save(issue) && !known.contains(issue));
    match new {
        Some(issue) => Err(CoreError::Config(format!(
            "invalid configuration ({}): {}",
            issue.field, issue.message
        ))),
        None => Ok(()),
    }
}

/// The permissions of the file that is about to be replaced. A read-only file is not: a rename
/// would not ask.
fn refuse_read_only(file: &Path) -> std::io::Result<Option<std::fs::Metadata>> {
    let metadata = match std::fs::metadata(file) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if metadata.permissions().readonly() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the file is read-only",
        ));
    }
    OpenOptions::new().write(true).open(file)?;
    Ok(Some(metadata))
}

/// Counter for unique sibling files of the settings file.
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// The new text next to the file it is for; removed again when it does not take its place.
struct TempFile {
    path: PathBuf,
    replaced: bool,
}

impl TempFile {
    fn write(target: &Path, text: &str, like: Option<&std::fs::Metadata>) -> std::io::Result<Self> {
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        let temp = Self {
            path: target.with_file_name(format!(
                ".{name}.tmp.{}.{}",
                std::process::id(),
                TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
            )),
            replaced: false,
        };
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Nobody else reads it before it has the permissions of the file it replaces. With
            // none there it stays its owner's.
            options.mode(0o600);
        }
        let mut file = options.open(&temp.path)?;
        file.write_all(text.as_bytes())?;
        if let Some(like) = like {
            #[cfg_attr(not(unix), allow(unused_mut))]
            let mut permissions = like.permissions();
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
                let own = file.metadata()?;
                // Only somebody who may give a file away can; the text is what matters.
                if (own.uid(), own.gid()) != (like.uid(), like.gid())
                    && fchown(&file, Some(like.uid()), Some(like.gid())).is_err()
                    && own.gid() != like.gid()
                {
                    // Another group is not to read what the file's own could.
                    permissions.set_mode(permissions.mode() & !0o070);
                }
            }
            file.set_permissions(permissions)?;
        }
        file.sync_all()?;
        Ok(temp)
    }

    fn replace(mut self, target: &Path) -> std::io::Result<()> {
        std::fs::rename(&self.path, target)?;
        self.replaced = true;
        Ok(())
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.replaced {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// How long a write waits for another GlintDiff's. One takes milliseconds.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// Held from reading the file to replacing it. The settings file itself is replaced by each
/// write, so the lock is on a file next to it. The system lets go of it with the process.
struct FileLock {
    /// `None` on a file system without locks.
    _file: Option<File>,
    #[cfg(unix)]
    path: PathBuf,
}

#[derive(Debug)]
enum LockError {
    Busy,
    Io(std::io::Error),
}

impl FileLock {
    fn take(target: &Path, wait: Duration) -> std::result::Result<Self, LockError> {
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        let path = target.with_file_name(format!(".{name}.lock"));
        let until = Instant::now() + wait;
        loop {
            let mut options = OpenOptions::new();
            options.write(true).create(true).truncate(false);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let file = options.open(&path).map_err(LockError::Io)?;
            match file.try_lock() {
                // Whoever held it before may have removed the file this handle is of.
                Ok(()) if is_file_at(&file, &path) => {
                    return Ok(Self {
                        _file: Some(file),
                        #[cfg(unix)]
                        path,
                    });
                }
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    if Instant::now() >= until {
                        return Err(LockError::Busy);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                // The change is made as it would be without locks.
                Err(TryLockError::Error(_)) => {
                    return Ok(Self {
                        _file: None,
                        #[cfg(unix)]
                        path,
                    });
                }
            }
        }
    }
}

impl FileLock {
    /// Removes the temporary files of writes that were killed. Whoever writes one holds the
    /// lock, so while it is held here none of them is in use.
    fn clear_left_behind(&self, target: &Path) {
        let (Some(_), Some(dir), Some(name)) = (&self._file, target.parent(), target.file_name())
        else {
            return;
        };
        let start = format!(".{}.tmp.", name.to_string_lossy());
        let number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        let is_ours = |name: &str| {
            name.strip_prefix(&start)
                .and_then(|rest| rest.split_once('.'))
                .is_some_and(|(process, count)| number(process) && number(count))
        };
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_name().to_str().is_some_and(is_ours)
                && entry.file_type().is_ok_and(|kind| kind.is_file())
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(unix)]
fn is_file_at(file: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (file.metadata(), std::fs::metadata(path)) {
        (Ok(held), Ok(there)) => (held.dev(), held.ino()) == (there.dev(), there.ino()),
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_file_at(_file: &File, _path: &Path) -> bool {
    // The lock file is left where it is there, so the handle is always of the one at the path.
    true
}

#[cfg(unix)]
impl Drop for FileLock {
    fn drop(&mut self) {
        // While it is still held, so nobody loses a file they have locked. A folder that is
        // kept under version control does not gain a file by a change of a setting.
        if self._file.is_some() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

type Job<A> = (Box<dyn FnOnce(&ConfigPaths) -> A + Send>, A);

/// Makes the writes of a running app, one after the other in the order they were asked for, on
/// a thread of its own that starts with the first one. `A` is what a write answers with, which
/// is the app's to choose. Dropping it waits for the writes that were asked for, so none is
/// lost when the app quits.
pub struct ConfigWriter<A> {
    paths: ConfigPaths,
    notify: Arc<dyn Fn() + Send + Sync>,
    thread: Option<(Sender<Job<A>>, JoinHandle<()>)>,
    answers: Receiver<A>,
    answer: Sender<A>,
    open: usize,
}

impl<A> std::fmt::Debug for ConfigWriter<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigWriter")
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

impl<A: Send + 'static> ConfigWriter<A> {
    /// `notify` is called on the writer's thread after each answer.
    pub fn new(paths: ConfigPaths, notify: impl Fn() + Send + Sync + 'static) -> Self {
        let (answer, answers) = channel();
        Self {
            paths,
            notify: Arc::new(notify),
            thread: None,
            answers,
            answer,
            open: 0,
        }
    }

    /// Asks for a write. `job` makes it and gives the answer; `failed` is the answer when it
    /// could not be made at all.
    pub fn run(&mut self, job: impl FnOnce(&ConfigPaths) -> A + Send + 'static, failed: A) {
        self.open += 1;
        if self.thread.is_none() {
            self.start();
        }
        let job: Job<A> = (Box::new(job), failed);
        let unsent = match &self.thread {
            Some((jobs, _)) => jobs.send(job).err().map(|unsent| unsent.0),
            None => Some(job),
        };
        if let Some((_, failed)) = unsent {
            let _ = self.answer.send(failed);
        }
    }

    fn start(&mut self) {
        let (jobs, asked) = channel::<Job<A>>();
        let paths = self.paths.clone();
        let notify = Arc::clone(&self.notify);
        let answer = self.answer.clone();
        let thread = std::thread::Builder::new()
            .name("glintdiff-settings".to_string())
            .spawn(move || {
                for (job, failed) in asked {
                    let made = catch_unwind(AssertUnwindSafe(|| job(&paths)));
                    let _ = answer.send(made.unwrap_or(failed));
                    notify();
                }
            });
        if let Ok(thread) = thread {
            self.thread = Some((jobs, thread));
        }
    }

    /// The next answer, when there is one. Never waits.
    pub fn poll(&mut self) -> Option<A> {
        let answer = self.answers.try_recv().ok()?;
        self.open = self.open.saturating_sub(1);
        Some(answer)
    }

    /// Waits for the next answer while a write is on its way: for tests and headless renders.
    pub fn wait(&mut self) -> Option<A> {
        if self.open == 0 {
            return None;
        }
        let answer = self.answers.recv().ok()?;
        self.open -= 1;
        Some(answer)
    }

    /// Whether a write is on its way.
    pub fn is_writing(&self) -> bool {
        self.open > 0
    }

    /// Ends the writer: waits for the writes that were asked for, but no longer than `wait`.
    /// `false` when one was still on its way then. It is left to its thread, which leaves the
    /// file whole wherever it is stopped.
    pub fn finish(mut self, wait: Duration) -> bool {
        let Some((jobs, thread)) = self.thread.take() else {
            return true;
        };
        drop(jobs);
        let until = Instant::now() + wait;
        while !thread.is_finished() {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let _ = thread.join();
        true
    }
}

impl<A> Drop for ConfigWriter<A> {
    fn drop(&mut self) {
        if let Some((jobs, thread)) = self.thread.take() {
            drop(jobs);
            let _ = thread.join();
        }
    }
}

/// Whether two configurations say the same in `config.toml`.
pub fn says_the_same(a: &AppConfig, b: &AppConfig) -> bool {
    same_table(&said(a), &said(b))
}

#[cfg(test)]
#[path = "config_write_tests.rs"]
mod tests;
