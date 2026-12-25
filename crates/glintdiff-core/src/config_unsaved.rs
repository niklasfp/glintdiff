//! What a running app uses that is not in `config.toml`, because it could not be written.
//!
//! A change applies in the app when it is made, also while the file cannot be read or written.
//! [`Unsaved`] says what of that the file does not have, setting by setting, and nothing here
//! writes it: the reader asks for that, with **Try again**. When the file has another value for
//! such a setting by now, the app says so and offers that value ([`NotSaved::is_overtaken`],
//! [`Unsaved::take`]).
//!
//! A later change is written by itself, whatever is not saved from before: its own values to
//! its own keys. It takes the place of what was not saved of the same settings; the rest of
//! that stays not saved, with its own reason.
//!
//! [`write_parts`] writes several changes so that one that cannot be written stops no other.
//!
//! `T` names what a change is about for the app: the rows of its page.

use crate::config::{AppConfig, blocks_settings_save};
use crate::config_paths::{ConfigPaths, SavedConfig};
use crate::config_write::{ConfigChanges, reason};

/// A change that is written, or not, as one.
#[derive(Clone, Debug, PartialEq)]
pub struct Part<T> {
    pub of: Vec<T>,
    pub changes: ConfigChanges,
    /// The settings the file was last seen with when this was first not saved.
    base: Option<Box<AppConfig>>,
    /// What the reader was told the file says when they asked for it again; `None` for a change
    /// made just now, which is written whatever the file says.
    told: Option<Box<AppConfig>>,
}

impl<T> Part<T> {
    pub fn new(of: Vec<T>, changes: ConfigChanges) -> Self {
        Self {
            of,
            changes,
            base: None,
            told: None,
        }
    }

    /// What to write of this to a file that says `file`; `None` when the reader has to be told
    /// first what it says.
    fn wanted(&self, file: &AppConfig, again: Again) -> Option<ConfigChanges> {
        match (again, &self.base, &self.told) {
            (Again::Last, Some(base), _) => Some(self.changes.not_overtaken(base, file)),
            (Again::Asked, _, Some(told)) if self.changes.is_overtaken(told, file) => None,
            // Made from what they were told, a login that goes with it is no surprise.
            (Again::Asked, _, Some(told)) => match self.changes.applied_to(told) {
                Ok(wanted) => Some(ConfigChanges::between(told, &wanted)),
                Err(_) => Some(self.changes.clone()),
            },
            _ => Some(self.changes.clone()),
        }
    }
}

/// A change the app uses and the file does not have.
#[derive(Clone, Debug, PartialEq)]
pub struct NotSaved<T> {
    part: Part<T>,
    /// Why the last attempt failed.
    pub reason: String,
}

impl<T> NotSaved<T> {
    pub fn of(&self) -> &[T] {
        &self.part.of
    }

    /// Whether `file` has another value for this by now than when it could not be written.
    pub fn is_overtaken(&self, file: &AppConfig) -> bool {
        let base = self.part.base.as_ref();
        base.is_some_and(|base| self.part.changes.is_overtaken(base, file))
    }
}

/// See the module documentation.
#[derive(Clone, Debug)]
pub struct Unsaved<T> {
    file: AppConfig,
    not_saved: Vec<NotSaved<T>>,
}

impl<T> Default for Unsaved<T> {
    fn default() -> Self {
        Self::new(AppConfig::default())
    }
}

impl<T> Unsaved<T> {
    /// Nothing is unsaved: the app uses `file`, which is what it read.
    pub fn new(file: AppConfig) -> Self {
        Self {
            file,
            not_saved: Vec::new(),
        }
    }

    /// The settings as the file had them when it was last read or written.
    pub fn file(&self) -> &AppConfig {
        &self.file
    }

    pub fn is_empty(&self) -> bool {
        self.not_saved.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &NotSaved<T>> {
        self.not_saved.iter()
    }

    /// `parts` were tried, and this came of it.
    pub fn answered(&mut self, parts: Vec<Part<T>>, written: &Written)
    where
        T: PartialEq,
    {
        for (at, part) in parts.into_iter().enumerate() {
            match written.failed.iter().find(|(failed, _)| *failed == at) {
                Some((_, reason)) => self.failed(part, reason.clone()),
                None => self.gives_way_to(&part),
            }
        }
        if let Some(file) = &written.file {
            self.saw(file.clone());
        }
    }

    /// `later` is about some of what is not saved: that is not what the app uses any more.
    fn gives_way_to(&mut self, later: &Part<T>)
    where
        T: PartialEq,
    {
        for old in &mut self.not_saved {
            if !old.part.changes.meets(&later.changes) {
                continue;
            }
            old.part.changes = old.part.changes.left_after(&later.changes, &self.file);
            // What is left is about the other rows, when there are any.
            if old.of().iter().any(|row| !later.of.contains(row)) {
                old.part.of.retain(|row| !later.of.contains(row));
            }
        }
        self.not_saved.retain(|old| !old.part.changes.is_empty());
    }

    fn failed(&mut self, mut part: Part<T>, reason: String)
    where
        T: PartialEq,
    {
        let meets = |old: &NotSaved<T>| old.part.changes.meets(&part.changes);
        // What was known when the first of them was not saved.
        let base = self.not_saved.iter().find(|old| meets(old));
        let base = base.and_then(|old| old.part.base.clone());
        let same_rows = |old: &NotSaved<T>| meets(old) && old.of() == part.of;
        if let Some(at) = self.not_saved.iter().position(same_rows) {
            let mut all = self.not_saved.remove(at).part.changes;
            all.go_on_with(part.changes);
            part.changes = all;
        }
        self.gives_way_to(&part);
        part.base = part.base.or(base);
        part.base.get_or_insert_with(|| Box::new(self.file.clone()));
        part.told = None;
        self.not_saved.push(NotSaved { part, reason });
    }

    /// The file says this now. A change it has by now, whoever wrote it, is saved.
    pub fn saw(&mut self, file: AppConfig) {
        self.not_saved.retain(|old| {
            let with = old.part.changes.applied_to(&file);
            !with.is_ok_and(|with| ConfigChanges::between(&file, &with).is_empty())
        });
        self.file = file;
    }

    /// Takes out what is not saved and passes `which`, to write it or to let go of it. The
    /// reader has seen which of it the file has other values for.
    pub fn take(&mut self, which: impl FnMut(&NotSaved<T>) -> bool) -> Vec<Part<T>> {
        let (taken, kept) = std::mem::take(&mut self.not_saved)
            .into_iter()
            .partition::<Vec<_>, _>(which);
        self.not_saved = kept;
        taken
            .into_iter()
            .map(|taken| Part {
                told: Some(Box::new(self.file.clone())),
                ..taken.part
            })
            .collect()
    }

    /// The settings the app uses: what the file says, what is not saved, and `asked`, which is
    /// on its way.
    pub fn in_use<'a>(&'a self, asked: impl IntoIterator<Item = &'a ConfigChanges>) -> AppConfig {
        self.in_use_without(None, asked)
    }

    /// The same without one of those that are not saved: what differs is what that one is for.
    pub fn in_use_without<'a>(
        &'a self,
        left_out: Option<&NotSaved<T>>,
        asked: impl IntoIterator<Item = &'a ConfigChanges>,
    ) -> AppConfig {
        let mut config = self.file.clone();
        let not_saved = self
            .not_saved
            .iter()
            .filter(|old| !left_out.is_some_and(|out| std::ptr::eq(*old, out)))
            .map(|old| &old.part.changes);
        for changes in not_saved.chain(asked) {
            if let Ok(next) = changes.applied_to(&config) {
                config = next;
            }
        }
        config
    }

    /// Lets go of what is not saved of the assistant, and answers with its rows.
    pub fn drop_assistant(&mut self) -> Vec<T> {
        let mut rows = Vec::new();
        for old in std::mem::take(&mut self.not_saved) {
            if old.part.changes.is_about(ASSISTANT) {
                rows.extend(old.part.of);
            } else {
                self.not_saved.push(old);
            }
        }
        rows
    }
}

/// The section of the assistant in the file.
const ASSISTANT: &str = "assistant";

/// Why the assistant of `config` cannot be used, as the check of a write says it.
pub fn assistant_problem(config: &AppConfig) -> Option<String> {
    config
        .validate(None)
        .into_iter()
        .find(|issue| {
            blocks_settings_save(issue)
                && issue
                    .field
                    .strip_prefix(ASSISTANT)
                    .is_some_and(|rest| rest.starts_with('.'))
        })
        .map(|issue| issue.message)
}

/// What came of writing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Written {
    /// The settings as the file has them now; `None` when there is no file or it cannot be
    /// read.
    pub file: Option<AppConfig>,
    /// Set when something was written.
    pub saved: Option<SavedConfig>,
    /// Which of the changes could not be written, and why.
    pub failed: Vec<(usize, String)>,
    /// Why the file cannot be read, when that is what stands in the way.
    pub unreadable: Option<String>,
}

/// What [`write_parts`] gives as the reason of a part that would take a value out of the file
/// the reader has not seen.
const OTHER_VALUE: &str = "the settings file has another value by now";

/// How a part is written that failed before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Again {
    /// The reader asked for it: all of it, unless the file has another value by now they have
    /// not been told of.
    Asked,
    /// The app closes: what of it takes no value out of the file somebody else wrote.
    Last,
}

/// Writes `parts` in one go. When that fails because of what one of them says, each is written
/// by itself, so one that cannot be written stops no other. Without any the file is only read.
pub fn write_parts<T>(paths: &ConfigPaths, parts: &[Part<T>], again: Again) -> Written {
    let mut out = Written::default();
    let mut left: Vec<usize> = (0..parts.len()).collect();
    if !parts.is_empty() {
        let tried = write_some(paths, parts, &left, again, &mut out);
        // One can need what another one brings, so they are gone through until none goes.
        let mut goes_on = tried.alone;
        left = tried.failed;
        while goes_on {
            let before = left.len();
            left.retain(|at| {
                let tried = write_some(paths, parts, &[*at], again, &mut out);
                !tried.failed.is_empty()
            });
            goes_on = !left.is_empty() && left.len() < before;
        }
        out.failed.retain(|(at, _)| left.contains(at));
    }
    // Without a folder for it there is no file to have a problem with.
    if out.file.is_none() && paths.file().is_some() {
        match paths.read() {
            Ok(now) => out.file = now,
            Err(e) => out.unreadable = Some(reason(&e)),
        }
    }
    out
}

/// What came of [`write_some`].
struct Tried {
    failed: Vec<usize>,
    /// The file could be read and nobody else was writing it: the failure is about what the
    /// changes say, and each has to be tried alone.
    alone: bool,
}

fn write_some<T>(
    paths: &ConfigPaths,
    parts: &[Part<T>],
    which: &[usize],
    again: Again,
    out: &mut Written,
) -> Tried {
    let mut failed = Vec::new();
    let mut seen = false;
    let written = paths.write_with(|file| {
        seen = true;
        let mut all = ConfigChanges::default();
        for &at in which {
            match parts[at].wanted(file, again) {
                Some(changes) => all.then(changes),
                None => failed.push((at, OTHER_VALUE.to_string())),
            }
        }
        (!all.is_empty()).then_some(all)
    });
    let mut alone = false;
    match written {
        Ok(Some(written)) => {
            out.file = Some(written.config);
            // The first write is the one that can have moved the file.
            out.saved.get_or_insert(written.saved);
        }
        Ok(None) => {}
        Err(e) => {
            let why = reason(&e);
            failed = which.iter().map(|at| (*at, why.clone())).collect();
            alone = seen && which.len() > 1;
        }
    }
    let tried = Tried {
        failed: failed.iter().map(|(at, _)| *at).collect(),
        alone,
    };
    out.failed.retain(|(at, _)| !which.contains(at));
    out.failed.extend(failed);
    out.failed.sort_unstable();
    tried
}

#[cfg(test)]
#[path = "config_unsaved_tests.rs"]
mod tests;
