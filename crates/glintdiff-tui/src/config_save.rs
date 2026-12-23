//! Writing settings from the terminal app. Every write goes through
//! [`glintdiff_core::config_write`], which changes only what is asked for in the file as it is
//! then; the event loop asks for it on the writer's thread and takes the answer as a message.

use glintdiff_core::config::AppConfig;
use glintdiff_core::config_paths::ConfigPaths;
use glintdiff_core::config_write::{ConfigChanges, reason, turn_review_queue_on};
use glintdiff_core::recent::RecentRepositories;
use glintdiff_core::review_queue::view_settings::{SavedViews, ViewForm, save_views};

/// What a write of settings answers with.
#[derive(Debug)]
pub(crate) enum Written {
    /// Settings' Save: the draft it was about, and the sentence the save reports or why
    /// nothing was written.
    Settings(Box<AppConfig>, Result<String, String>),
    /// The Review Queue was turned on from its own screen.
    TurnedOn(Result<String, String>),
    /// The queue's Save as view.
    View(Box<ViewForm>, Result<Option<SavedViews>, String>),
}

/// The answer to a write that never ran.
const NOT_RUN: &str = "the settings could not be saved";

/// One write, to be made with [`WriteJob::run`] on any thread.
#[derive(Debug)]
pub(crate) enum WriteJob {
    /// `changes` are what makes the running settings into the draft.
    Settings {
        changes: ConfigChanges,
        draft: Box<AppConfig>,
    },
    TurnQueueOn,
    SaveView(Box<ViewForm>),
}

impl WriteJob {
    pub(crate) fn run(self, paths: &ConfigPaths) -> Written {
        match self {
            Self::Settings { changes, draft } => {
                let saved = save_changes(paths, &changes);
                Written::Settings(draft, saved)
            }
            Self::TurnQueueOn => Written::TurnedOn(
                turn_review_queue_on(paths).map(|written| written.saved.message()),
            ),
            Self::SaveView(mut form) => {
                let outcome = save_views(paths, &mut form, |form, views| form.submit(views));
                Written::View(form, outcome)
            }
        }
    }

    /// The answer when the write could not be made at all.
    pub(crate) fn failed(&self) -> Written {
        let why = NOT_RUN.to_string();
        match self {
            Self::Settings { draft, .. } => Written::Settings(draft.clone(), Err(why)),
            Self::TurnQueueOn => Written::TurnedOn(Err(why)),
            Self::SaveView(form) => Written::View(form.clone(), Err(why)),
        }
    }
}

/// Writes `changes` and deletes what the settings, as they are in the file then, say is not
/// kept any more.
fn save_changes(paths: &ConfigPaths, changes: &ConfigChanges) -> Result<String, String> {
    let written = paths.write(changes).map_err(|e| reason(&e))?;
    if !written.config.ui.remember_recent_repositories
        && let Some(file) = paths.recent_file()
    {
        let _ = RecentRepositories::clear(file);
    }
    // The queue is off: the listings and snoozes it kept are not kept any more.
    if !written.config.review_queue.enabled {
        crate::queue_runs::delete_queue_files(paths);
    }
    Ok(written.saved.message())
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use glintdiff_core::config_paths::{PathEnv, Platform};

    use super::*;
    use crate::queue_runs::QueueRuns;

    fn paths_in(state: &Path) -> ConfigPaths {
        ConfigPaths::from_env(&PathEnv {
            platform: Platform::Unix,
            xdg_config_home: Some(state.join("config").into()),
            xdg_state_home: Some(state.join("state").into()),
            ..PathEnv::default()
        })
    }

    fn turn_on(paths: &ConfigPaths) -> Result<String, String> {
        match WriteJob::TurnQueueOn.run(paths) {
            Written::TurnedOn(outcome) => outcome,
            other => panic!("another answer: {other:?}"),
        }
    }

    #[test]
    fn a_settings_file_that_cannot_be_parsed_is_not_overwritten_by_turning_the_queue_on() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());
        let file = paths.file().unwrap().to_path_buf();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let broken = "[ui]\ntheme = \"nord\"\n[diff\ncontext_lines = 9\n";
        std::fs::write(&file, broken).unwrap();

        let sentence = turn_on(&paths).unwrap_err();
        assert!(
            sentence.starts_with("The Review Queue stays off: "),
            "{sentence}"
        );
        assert!(sentence.contains("config.toml"), "{sentence}");
        assert!(sentence.contains("cannot be read"), "{sentence}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);
    }

    #[test]
    fn turning_the_queue_on_changes_only_its_switch_in_the_file() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());
        let mut saved = AppConfig::default();
        saved.ui.theme = "nord".to_string();
        saved.diff.context_lines = 9;
        saved.review_queue.enabled = false;
        paths.save(&saved).unwrap();

        turn_on(&paths).unwrap();
        let after = paths.load().unwrap();
        assert!(after.review_queue.enabled);
        saved.review_queue.enabled = true;
        assert_eq!(after, saved);
    }

    #[test]
    fn a_write_runs_on_its_own_thread_and_wakes_the_event_loop() {
        let home = tempfile::tempdir().unwrap();
        let paths = paths_in(home.path());
        let wake = Arc::new(AtomicBool::new(false));
        let mut runs = QueueRuns::new(Arc::clone(&wake));
        assert!(runs.written().is_none());
        let mut draft = AppConfig::default();
        draft.ui.theme = "nord".to_string();
        let job = WriteJob::Settings {
            changes: ConfigChanges::between(&AppConfig::default(), &draft),
            draft: Box::new(draft.clone()),
        };
        runs.write(job, &paths);
        runs.stop();
        let until = Instant::now() + Duration::from_secs(20);
        let answer = loop {
            if let Some(answer) = runs.written() {
                break answer;
            }
            assert!(Instant::now() < until, "no answer");
            std::thread::sleep(Duration::from_millis(2));
        };
        let Written::Settings(about, Ok(sentence)) = answer else {
            panic!("not saved: {answer:?}");
        };
        assert_eq!(*about, draft);
        assert!(sentence.starts_with("Saved settings to "), "{sentence}");
        assert_eq!(paths.load().unwrap(), draft);
        while !wake.load(Ordering::Acquire) {
            assert!(Instant::now() < until, "not woken");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
