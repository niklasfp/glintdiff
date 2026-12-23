//! The changes of a running app that could not be written to `config.toml` yet.
//!
//! A change applies in the app when it is made, also while the file cannot be read or written.
//! [`Unwritten`] holds such changes and tries them again with every later write:
//!
//! - All of them are written together with the new one. When that fails because of what one of
//!   them says, each is tried alone, so a change that cannot be written never keeps another
//!   one from being saved. Each keeps its own reason.
//! - A change is dropped when the file has another value for that setting by now than the one
//!   it was made from. Whoever wrote that did so later, and knew what the file said.
//!
//! `T` names what a change is about for the app, such as the rows of its page. It lives on the
//! thread that writes ([`crate::config_write::ConfigWriter`]).

use crate::config::AppConfig;
use crate::config_paths::{ConfigPaths, SavedConfig};
use crate::config_write::{ConfigChanges, reason};

#[derive(Debug)]
struct Waiting<T> {
    of: T,
    changes: ConfigChanges,
    reason: String,
    /// It was made just now: the file is changed whatever it says.
    new: bool,
}

/// See the module documentation.
#[derive(Debug)]
pub struct Unwritten<T> {
    /// The settings as the file had them when it was last read.
    known: Option<AppConfig>,
    waiting: Vec<Waiting<T>>,
}

impl<T> Default for Unwritten<T> {
    fn default() -> Self {
        Self {
            known: None,
            waiting: Vec::new(),
        }
    }
}

/// What came of writing.
#[derive(Clone, Debug, PartialEq)]
pub struct Attempt<T> {
    /// The settings as the file has them now; `None` when there is no file or it cannot be
    /// read.
    pub file: Option<AppConfig>,
    /// Set when something was written.
    pub saved: Option<SavedConfig>,
    /// What still waits, oldest first, and why each of it does.
    pub failed: Vec<(T, String)>,
    /// All of it, to be made to `file` for the settings the app runs with.
    pub waiting: ConfigChanges,
    /// What was dropped, because the file says something else by now.
    pub overtaken: Vec<T>,
    /// Why the file cannot be read, when that is what stands in the way.
    pub unreadable: Option<String>,
}

impl<T: Clone> Unwritten<T> {
    /// What the app started with, for the first change it makes.
    pub fn starts_from(&mut self, config: &AppConfig) {
        self.known.get_or_insert_with(|| config.clone());
    }

    /// The file was read or written by somebody else of this app.
    pub fn saw(&mut self, file: &AppConfig) {
        self.known = Some(file.clone());
    }

    /// Everything that waits.
    pub fn changes(&self) -> ConfigChanges {
        let mut all = ConfigChanges::default();
        for waiting in &self.waiting {
            all.then(waiting.changes.clone());
        }
        all
    }

    /// Writes `change` and what waits. Without either the file is only read.
    pub fn write(&mut self, paths: &ConfigPaths, change: Option<(T, ConfigChanges)>) -> Attempt<T> {
        if let Some((of, changes)) = change {
            self.waiting.push(Waiting {
                of,
                changes,
                reason: String::new(),
                new: true,
            });
        }
        let mut saved = None;
        let mut overtaken = Vec::new();
        // Whether the file could be read and nobody else was writing it: then a failure is about
        // what the changes say, and each has to be tried alone.
        let mut seen = None;
        if !self.waiting.is_empty() {
            let known = self.known.take().unwrap_or_default();
            let waiting = &mut self.waiting;
            let written = paths.write_with(|file| {
                seen = Some(file.clone());
                waiting.retain(|change| {
                    let keep = change.new || !change.changes.is_overtaken(&known, file);
                    if !keep {
                        overtaken.push(change.of.clone());
                    }
                    keep
                });
                let mut all = ConfigChanges::default();
                for change in waiting.iter() {
                    all.then(change.changes.clone());
                }
                (!all.is_empty()).then_some(all)
            });
            self.known = Some(seen.clone().unwrap_or(known));
            match written {
                Ok(done) => {
                    self.waiting.clear();
                    if let Some(done) = done {
                        self.known = Some(done.config);
                        saved = Some(done.saved);
                    }
                }
                Err(_) if seen.is_some() && self.waiting.len() > 1 => {
                    saved = self.write_each(paths);
                }
                Err(e) => {
                    let why = reason(&e);
                    for change in &mut self.waiting {
                        change.reason.clone_from(&why);
                    }
                }
            }
            for change in &mut self.waiting {
                change.new = false;
            }
        }
        let mut unreadable = None;
        let mut file = saved.is_some().then(|| self.known.clone()).flatten();
        // Without a folder for it there is no file to have a problem with.
        if file.is_none() && paths.file().is_some() {
            match paths.read() {
                Ok(now) => {
                    // What waits is still to be compared with what it was made from.
                    if self.waiting.is_empty() && now.is_some() {
                        self.known.clone_from(&now);
                    }
                    file = now;
                }
                Err(e) => unreadable = Some(reason(&e)),
            }
        }
        Attempt {
            file,
            saved,
            failed: self
                .waiting
                .iter()
                .map(|change| (change.of.clone(), change.reason.clone()))
                .collect(),
            waiting: self.changes(),
            overtaken,
            unreadable,
        }
    }

    /// Writes each change by itself, in the order they were made.
    fn write_each(&mut self, paths: &ConfigPaths) -> Option<SavedConfig> {
        let mut saved: Option<SavedConfig> = None;
        let mut failed: Vec<Waiting<T>> = Vec::new();
        for mut change in std::mem::take(&mut self.waiting) {
            match paths.write(&change.changes) {
                Ok(done) => {
                    self.known = Some(done.config);
                    // The first write is the one that can have moved the file.
                    saved.get_or_insert(done.saved);
                    // What was said later about the same setting is what counts.
                    for older in &mut failed {
                        older.changes.give_way_to(&change.changes);
                    }
                }
                Err(e) => {
                    change.reason = reason(&e);
                    failed.push(change);
                }
            }
        }
        failed.retain(|change| !change.changes.is_empty());
        self.waiting = failed;
        saved
    }
}

#[cfg(test)]
#[path = "config_unwritten_tests.rs"]
mod tests;
