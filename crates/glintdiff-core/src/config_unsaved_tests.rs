use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;

use super::*;
use crate::config::{AssistantBackend, McpServerConfig};
use crate::review_queue::QueueView;

type Row = &'static str;

/// An app with its settings file, whose writes are made at once.
struct App {
    _dir: TempDir,
    paths: ConfigPaths,
    file: PathBuf,
    config: AppConfig,
    unsaved: Unsaved<Row>,
}

impl App {
    fn start(text: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        fs::write(&file, text).unwrap();
        let paths = ConfigPaths::for_file(&file);
        let config = paths.load().unwrap();
        Self {
            _dir: dir,
            paths,
            file,
            unsaved: Unsaved::new(config.clone()),
            config,
        }
    }

    fn change(&mut self, of: Row, change: impl FnOnce(&mut AppConfig)) {
        let before = self.config.clone();
        change(&mut self.config);
        let changes = ConfigChanges::between(&before, &self.config);
        let part = self.unsaved.joined(Part::new(vec![of], changes), true);
        self.try_parts(part.into_iter().collect());
    }

    fn try_parts(&mut self, parts: Vec<Part<Row>>) {
        let written = write_parts(&self.paths, &parts, Again::Asked);
        self.unsaved.answered(parts, &written);
        if written.file.is_some() {
            self.config = self.unsaved.in_use([]);
        }
    }

    /// Settings opens: the file is read.
    fn read(&mut self) {
        self.try_parts(Vec::new());
    }

    fn try_again(&mut self, row: Row) {
        let parts = self.unsaved.take(|not_saved| not_saved.of().contains(&row));
        self.try_parts(parts);
    }

    fn try_all_again(&mut self) {
        let parts = self.unsaved.take(|_| true);
        self.try_parts(parts);
    }

    fn write(&self, text: &str) {
        fs::write(&self.file, text).unwrap();
    }

    fn text(&self) -> String {
        fs::read_to_string(&self.file).unwrap()
    }

    fn not_saved(&self) -> Vec<Row> {
        self.unsaved.iter().flat_map(|n| n.of().to_vec()).collect()
    }

    fn overtaken(&self) -> Vec<Row> {
        self.unsaved
            .iter()
            .filter(|n| n.is_overtaken(self.unsaved.file()))
            .flat_map(|n| n.of().to_vec())
            .collect()
    }
}

const DAMAGED: &str = "[diff\n";

fn context(lines: usize) -> impl FnOnce(&mut AppConfig) {
    move |c| c.diff.context_lines = lines as _
}

fn view(name: &str) -> QueueView {
    QueueView {
        name: name.to_string(),
        query: "author:@me".to_string(),
    }
}

#[test]
fn a_change_that_was_not_saved_is_written_only_when_it_is_asked_for() {
    let text = "[diff]\ncontext_lines = 5\n";
    let mut app = App::start(text);
    app.write(DAMAGED);
    app.change("context", context(7));
    assert_eq!(app.not_saved(), ["context"]);

    app.write(text);
    app.read();
    app.change("theme", |c| c.ui.theme = "nord".to_string());
    assert_eq!(app.text(), format!("{text}\n[ui]\ntheme = \"nord\"\n"));
    assert_eq!(app.not_saved(), ["context"]);
    assert_eq!(app.config.diff.context_lines, 7, "it is in use");

    app.try_again("context");
    assert!(app.unsaved.is_empty());
    assert!(app.text().starts_with("[diff]\ncontext_lines = 7\n"));
}

#[test]
fn a_value_the_file_has_by_then_is_known_and_can_be_overruled() {
    let mut app = App::start("[diff]\ncontext_lines = 5\nsoft_wrap = true\n");
    app.write(DAMAGED);
    app.change("context", context(7));
    app.change("wrap", |c| c.diff.soft_wrap = false);
    assert!(app.overtaken().is_empty());

    app.write("[diff]\ncontext_lines = 12\nsoft_wrap = true\n");
    app.read();
    assert_eq!(app.overtaken(), ["context"]);
    assert_eq!(app.unsaved.file().diff.context_lines, 12);
    assert_eq!(app.config.diff.context_lines, 7, "nothing was asked for");

    app.try_again("context");
    assert_eq!(app.not_saved(), ["wrap"]);
    assert_eq!(app.text(), "[diff]\ncontext_lines = 7\nsoft_wrap = true\n");

    // Or the file's value is used.
    app.write(DAMAGED);
    app.change("context", context(9));
    app.write("[diff]\ncontext_lines = 20\n");
    app.read();
    app.unsaved.take(|n| n.of().contains(&"context"));
    assert_eq!(app.unsaved.in_use([]).diff.context_lines, 20);
}

#[test]
fn a_value_nobody_was_told_of_is_not_overwritten_by_trying_again() {
    let mut app = App::start("[diff]\ncontext_lines = 5\n");
    app.write(DAMAGED);
    app.change("context", context(7));
    app.change("theme", |c| c.ui.theme = "nord".to_string());
    // Mended since the page was last told what the file says.
    app.write("[diff]\ncontext_lines = 12\n");
    app.try_all_again();
    assert_eq!(app.config.ui.theme, "nord");
    assert_eq!(app.not_saved(), ["context"]);
    assert_eq!(app.overtaken(), ["context"], "it is said now");
    let now = app.paths.load().unwrap();
    assert_eq!(
        (now.diff.context_lines, now.ui.theme.as_str()),
        (12, "nord")
    );

    // Told, the reader asks for it once more; and is told again of yet another value.
    app.write("[diff]\ncontext_lines = 15\n");
    app.try_again("context");
    assert_eq!(app.overtaken(), ["context"]);
    // An attempt that fails for another reason changes nothing about that.
    let text = app.text();
    app.write(DAMAGED);
    app.try_again("context");
    assert_eq!(app.overtaken(), ["context"]);
    app.write(&text);
    app.try_again("context");
    assert!(app.unsaved.is_empty());
    assert_eq!(app.text(), "[diff]\ncontext_lines = 7\n");
}

#[test]
fn a_value_someone_wrote_as_it_was_wanted_is_saved() {
    let mut app = App::start("");
    app.write(DAMAGED);
    app.change("context", context(7));
    app.write("[diff]\ncontext_lines = 7\n");
    app.read();
    assert!(app.unsaved.is_empty());
}

#[test]
fn a_later_change_of_the_same_setting_that_is_written_ends_it() {
    let mut app = App::start("[diff]\ncontext_lines = 5\n");
    app.write(DAMAGED);
    app.change("context", context(7));
    app.write("[diff]\ncontext_lines = 12\n");
    app.change("context", context(9));
    assert!(app.unsaved.is_empty());
    assert_eq!(app.text(), "[diff]\ncontext_lines = 9\n");
}

#[test]
fn one_that_cannot_be_written_stops_no_other() {
    let mut app = App::start("[assistant.acp]\ncommand = \"my-agent\"\n");
    // Somebody took the command away: an assistant without one is refused.
    app.write("# theirs\n");
    app.change("assistant", |c| c.assistant.backend = AssistantBackend::Acp);
    assert_eq!(app.not_saved(), ["assistant"]);
    let reason = app.unsaved.iter().next().unwrap().reason.clone();
    assert!(reason.contains("assistant.acp.command"), "{reason}");

    let text = app.text();
    app.write(DAMAGED);
    app.change("context", context(7));
    app.change("wrap", |c| c.diff.soft_wrap = !c.diff.soft_wrap);
    app.write(&text);
    app.try_all_again();
    assert_eq!(app.not_saved(), ["assistant"]);
    assert!(app.text().contains("context_lines = 7\nsoft_wrap"));

    // Another choice for the same setting takes its place.
    app.change("assistant", |c| {
        c.assistant.backend = AssistantBackend::Anthropic;
    });
    assert!(app.unsaved.is_empty());
    assert!(app.text().contains("backend = \"anthropic\""));
}

#[test]
fn one_that_needs_another_is_written_after_it() {
    let mut app = App::start("");
    app.write("[assistant.anthropic]\nmax_tokens = 5\n");
    let known = AppConfig::default();
    let with = |change: &dyn Fn(&mut AppConfig)| {
        let mut after = known.clone();
        change(&mut after);
        ConfigChanges::between(&known, &after)
    };
    let parts = vec![
        Part::new(vec!["bad"], with(&|c| c.assistant.max_tool_rounds = 0)),
        Part::new(
            vec!["backend"],
            with(&|c| c.assistant.backend = AssistantBackend::Acp),
        ),
        Part::new(
            vec!["command"],
            with(&|c| c.assistant.acp.command = "my-agent".to_string()),
        ),
    ];
    app.try_parts(parts);
    assert_eq!(app.not_saved(), ["bad"]);
    assert_eq!(app.config.assistant.backend, AssistantBackend::Acp);
}

#[test]
fn a_list_keeps_what_was_added_by_others_meanwhile() {
    let mut app = App::start("");
    app.write(DAMAGED);
    app.change("views", |c| c.review_queue.views.push(view("A")));
    app.change("views", |c| c.review_queue.views.push(view("B")));
    app.write("[[review_queue.views]]\nname = \"Theirs\"\nquery = \"author:@me\"\n");
    app.read();
    assert_eq!(app.not_saved(), ["views"], "one list");
    assert!(app.overtaken().is_empty(), "both can be in it");
    assert_eq!(app.config.review_queue.views.len(), 3);
    app.try_again("views");
    let mut names: Vec<String> = app.paths.load().unwrap().review_queue.views[..]
        .iter()
        .map(|view| view.name.clone())
        .collect();
    names.sort();
    assert_eq!(names, ["A", "B", "Theirs"]);
}

#[test]
fn what_was_never_written_is_taken_back() {
    let text = "[comments]\nlabels = [ { name = \"idea\" }, { name = \"todo\" } ]\n\n\
                [mcp_servers.linear]\ntransport = \"stdio\"\ncommand = \"npx\"\n";
    let mut app = App::start(text);
    let start = app.config.clone();
    app.write(DAMAGED);
    app.change("server", |c| c.mcp_servers.clear());
    app.change("label", |c| {
        c.comments.labels.pop();
    });
    app.change("context", context(7));
    assert_eq!(app.not_saved(), ["server", "label", "context"]);

    let McpServerConfig::Stdio { .. } = &start.mcp_servers["linear"] else {
        panic!("a command");
    };
    app.change("server", |c| c.mcp_servers = start.mcp_servers.clone());
    app.change("label", |c| c.comments = start.comments.clone());
    app.change("context", context(3));
    assert!(app.unsaved.is_empty(), "{:?}", app.not_saved());
    assert_eq!(app.config, start);
    assert_eq!(app.text(), DAMAGED, "nothing to write");
}

#[test]
fn a_later_write_on_its_way_is_not_undone_by_one_that_failed() {
    let mut app = App::start("[diff]\ncontext_lines = 5\n");
    let change = |from: usize, to: usize| {
        let mut before = AppConfig::default();
        before.diff.context_lines = from as _;
        let mut after = before.clone();
        after.diff.context_lines = to as _;
        Part::new(vec!["context"], ConfigChanges::between(&before, &after))
    };
    // Both were asked for before the first was answered.
    let (first, second) = (change(5, 7), change(7, 9));
    let failed = Written {
        failed: vec![(0, "why".to_string())],
        ..Written::default()
    };
    app.unsaved.answered(vec![first], &failed);
    assert_eq!(
        app.unsaved.in_use([&second.changes]).diff.context_lines,
        9,
        "what was asked for last"
    );
    // One more while that is on its way is written whatever it was before.
    assert!(app.unsaved.joined(change(9, 5), false).is_some());
    app.try_parts(vec![second]);
    assert!(app.unsaved.is_empty());
    assert_eq!(app.config.diff.context_lines, 9);
}

#[test]
fn the_last_attempt_leaves_alone_what_somebody_else_wrote() {
    let mut app = App::start("[diff]\ncontext_lines = 5\nsoft_wrap = true\n");
    app.write(DAMAGED);
    // Both by one press.
    app.change("diff", |c| {
        c.diff.context_lines = 7;
        c.diff.soft_wrap = false;
    });
    app.change("views", |c| c.review_queue.views.push(view("Mine")));
    app.write(
        "[diff]\ncontext_lines = 12\nsoft_wrap = true\n\n\
         [[review_queue.views]]\nname = \"Theirs\"\nquery = \"author:@me\"\n",
    );
    let parts = app.unsaved.take(|_| true);
    write_parts(&app.paths, &parts, Again::Last);
    let now = app.paths.load().unwrap();
    assert_eq!(now.diff.context_lines, 12);
    assert!(!now.diff.soft_wrap, "nobody else changed this one");
    assert_eq!(now.review_queue.views.len(), 2);
}

#[test]
fn without_a_file_nothing_is_read_and_nothing_is_wrong() {
    let mut app = App::start("");
    fs::remove_file(&app.file).unwrap();
    let read = write_parts::<Row>(&app.paths, &[], Again::Asked);
    assert_eq!(read, Written::default());
    app.change("context", context(7));
    assert!(app.unsaved.is_empty());
    assert_eq!(app.text(), "[diff]\ncontext_lines = 7\n");
}

#[test]
fn an_assistant_that_cannot_be_started_is_a_problem() {
    let mut config = AppConfig::default();
    config.diff.context_lines = 100_000;
    assert_eq!(assistant_problem(&config), None);
    config.assistant.backend = AssistantBackend::Acp;
    assert!(assistant_problem(&config).is_some());
    config.assistant.acp.command = "my-agent".to_string();
    assert_eq!(assistant_problem(&config), None);
}
