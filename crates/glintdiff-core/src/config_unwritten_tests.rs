use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;

use super::*;
use crate::config::AssistantBackend;
use crate::review_queue::QueueView;

/// An app with its settings file, whose writes are made at once.
struct App {
    _dir: TempDir,
    paths: ConfigPaths,
    file: PathBuf,
    config: AppConfig,
    unwritten: Unwritten<&'static str>,
}

impl App {
    fn start(text: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(&file, text).unwrap();
        let paths = ConfigPaths::for_file(&file);
        let config = paths.load().unwrap();
        let mut unwritten = Unwritten::default();
        unwritten.starts_from(&config);
        Self {
            _dir: dir,
            paths,
            file,
            config,
            unwritten,
        }
    }

    fn change(
        &mut self,
        of: &'static str,
        change: impl FnOnce(&mut AppConfig),
    ) -> Attempt<&'static str> {
        let before = self.config.clone();
        change(&mut self.config);
        let changes = ConfigChanges::between(&before, &self.config);
        let attempt = self.unwritten.write(&self.paths, Some((of, changes)));
        self.adopt(&attempt);
        attempt
    }

    fn sync(&mut self) -> Attempt<&'static str> {
        let attempt = self.unwritten.write(&self.paths, None);
        self.adopt(&attempt);
        attempt
    }

    fn adopt(&mut self, attempt: &Attempt<&'static str>) {
        if let Some(file) = &attempt.file {
            self.config = attempt.waiting.applied_to(file).unwrap();
        }
    }

    fn write(&self, text: &str) {
        fs::write(&self.file, text).unwrap();
    }

    fn text(&self) -> String {
        fs::read_to_string(&self.file).unwrap()
    }
}

fn context(lines: usize) -> impl FnOnce(&mut AppConfig) {
    move |c| c.diff.context_lines = lines as _
}

fn failed(attempt: &Attempt<&'static str>) -> Vec<&'static str> {
    attempt.failed.iter().map(|(of, _)| *of).collect()
}

#[test]
fn a_change_waits_for_a_damaged_file_and_is_written_once_it_is_mended() {
    let mut app = App::start("[diff]\ncontext_lines = 5\n");
    app.write("[diff\n");
    let attempt = app.change("context", context(7));
    assert_eq!(failed(&attempt), ["context"]);
    assert!(attempt.unreadable.is_some() && attempt.file.is_none());
    // Changed once more while it waits: neither was ever in the file.
    app.change("context", context(9));
    assert_eq!(app.config.diff.context_lines, 9);
    assert_eq!(app.text(), "[diff\n");

    app.write("# mended\n[diff]\ncontext_lines = 5\n");
    let attempt = app.sync();
    assert!(attempt.failed.is_empty() && attempt.overtaken.is_empty());
    assert!(attempt.unreadable.is_none());
    assert_eq!(app.text(), "# mended\n[diff]\ncontext_lines = 9\n");
}

#[test]
fn a_waiting_change_never_overwrites_a_newer_value() {
    let mut app = App::start("[diff]\ncontext_lines = 5\n");
    app.write("[diff\n");
    app.change("context", context(7));
    app.change("theme", |c| c.ui.theme = "nord".to_string());

    let mended = "[diff]\ncontext_lines = 12\n";
    app.write(mended);
    let attempt = app.sync();
    assert_eq!(attempt.overtaken, ["context"]);
    assert!(attempt.failed.is_empty());
    assert_eq!(app.config.diff.context_lines, 12);
    // The other one was not in question.
    assert_eq!(app.text(), format!("{mended}\n[ui]\ntheme = \"nord\"\n"));
    assert!(app.sync().overtaken.is_empty(), "said once");
}

#[test]
fn a_value_someone_wrote_as_it_was_wanted_is_not_in_the_way() {
    let mut app = App::start("");
    app.write("[diff\n");
    app.change("context", context(7));
    app.write("[diff]\ncontext_lines = 7\n");
    let attempt = app.sync();
    assert!(attempt.failed.is_empty() && attempt.overtaken.is_empty());
    assert_eq!(app.text(), "[diff]\ncontext_lines = 7\n");
}

#[test]
fn a_new_change_is_written_whatever_the_file_says_by_now() {
    let mut app = App::start("[diff]\ncontext_lines = 5\n");
    app.write("[diff]\ncontext_lines = 12\n");
    let attempt = app.change("context", context(7));
    assert!(attempt.failed.is_empty() && attempt.overtaken.is_empty());
    assert_eq!(app.text(), "[diff]\ncontext_lines = 7\n");
}

#[test]
fn a_change_that_cannot_be_written_holds_up_no_other() {
    let mut app = App::start("[assistant.acp]\ncommand = \"my-agent\"\n");
    // Somebody took the command away: an assistant without one is refused.
    app.write("# theirs\n");
    let attempt = app.change("assistant", |c| c.assistant.backend = AssistantBackend::Acp);
    assert_eq!(failed(&attempt), ["assistant"]);
    assert!(attempt.failed[0].1.contains("assistant.acp.command"));

    let attempt = app.change("context", context(7));
    assert_eq!(failed(&attempt), ["assistant"], "only the one that failed");
    assert_eq!(app.text(), "# theirs\n\n[diff]\ncontext_lines = 7\n");
    let attempt = app.change("theme", |c| c.ui.theme = "nord".to_string());
    assert_eq!(failed(&attempt), ["assistant"]);
    assert_eq!(app.config.diff.context_lines, 7);
    assert_eq!(app.config.ui.theme, "nord");

    // Both wait for a damaged file, and only one of them can be written after that.
    let text = app.text();
    app.write("[diff\n");
    let attempt = app.change("wrap", |c| c.diff.soft_wrap = !c.diff.soft_wrap);
    assert_eq!(failed(&attempt), ["assistant", "wrap"]);
    app.write(&text);
    let attempt = app.sync();
    assert_eq!(failed(&attempt), ["assistant"]);
    assert!(app.text().contains("soft_wrap"));

    // Another choice for the same setting takes the place of the one that waits.
    let attempt = app.change("assistant", |c| {
        c.assistant.backend = AssistantBackend::Anthropic;
    });
    assert!(attempt.failed.is_empty(), "{:?}", attempt.failed);
    assert!(app.text().contains("backend = \"anthropic\""));
}

#[test]
fn a_list_that_waits_keeps_what_was_added_after_it() {
    let view = |name: &str| QueueView {
        name: name.to_string(),
        query: "author:@me".to_string(),
    };
    let mut app = App::start("");
    app.write("[diff\n");
    app.change("views", |c| c.review_queue.views.push(view("A")));
    app.change("views", |c| c.review_queue.views.push(view("B")));
    app.write("");
    assert!(app.sync().failed.is_empty());
    assert_eq!(
        app.paths.load().unwrap().review_queue.views,
        [view("A"), view("B")]
    );
}

#[test]
fn without_a_file_nothing_is_read_and_nothing_is_wrong() {
    let mut app = App::start("");
    fs::remove_file(&app.file).unwrap();
    let attempt = app.sync();
    assert_eq!((attempt.file, attempt.unreadable), (None, None));
    let attempt = app.change("context", context(7));
    assert!(attempt.failed.is_empty() && attempt.saved.is_some());
    assert!(app.unwritten.changes().is_empty());
}
