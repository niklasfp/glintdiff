//! What Settings edits in rows: comment labels and queue views, which are settings and apply at
//! once, and the issue tracker patterns of the open repository, which are not in `config.toml`.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::settings::{SettingsFile, retype, search, show, start, window_at};
use super::*;
use crate::settings::SettingsSection;
use crate::settings::labels::LABEL_NAME_INPUT_KEY;
use crate::settings::patterns::PATTERN_PREFIX_INPUT_KEY;
use crate::settings::views::{
    HOME_VIEW_SELECT_KEY, VIEW_NAME_INPUT_KEY, VIEW_QUERY_CHECK_KEY, VIEW_QUERY_INPUT_KEY,
};
use glintdiff_core::autolink_settings::NoticeKind;
use glintdiff_core::autolinks::Autolink;
use glintdiff_core::comment_label_settings::LabelRowId;
use glintdiff_core::comment_labels::LabelIcon;
use glintdiff_core::config::AppConfig;
use glintdiff_core::providers::github::GitHubRepoRef;
use glintdiff_core::review_queue::view_settings::{BUILTIN_NOTE, CUSTOM_SEARCH_NOTE};
use glintdiff_core::settings_changes::SettingId;

// ----- Issue tracker patterns ------------------------------------------------------------------

/// Settings at the patterns of the fixture's repository.
fn patterns_window(fx: &Fixture, file: &SettingsFile) -> Runtime<AppState> {
    window_at(start(fx, file), SettingsSection::Patterns)
}

/// Types into the two fields of the card, as the fields' change handler does.
fn type_pattern(rt: &mut Runtime<AppState>, prefix: &str, template: &str) {
    rt.update(|s, _| {
        s.patterns_ui.prefix = rune::TextEdit::new(prefix);
        s.patterns_ui.template = rune::TextEdit::new(template);
        s.pattern_inputs_changed();
    });
    settle(rt);
}

fn pattern_notice(rt: &Runtime<AppState>) -> (String, bool) {
    let notice = rt.state.patterns_ui.form.notice.clone().expect("a notice");
    let is_error = notice.is_error();
    (notice.text, is_error)
}

fn issue_url(rt: &Runtime<AppState>) -> Option<String> {
    let issue = rt.state.external.primary_issue.as_ref()?;
    issue.url.clone()
}

#[test]
fn patterns_are_added_edited_and_removed_where_they_are_listed() {
    let fx = create_issue_fixture();
    let mut rt = patterns_window(&fx, &SettingsFile::missing());

    // Whose they are, and the stored one with what it links.
    assert_eq!(
        text_of_key(&rt, "settings-patterns-scope"),
        "Only for acme/widgets: other repositories have patterns of their own."
    );
    let note = text_of_key(&rt, "settings-patterns-note");
    assert!(
        !note.contains("Save") && !note.contains("Cancel") && !note.contains("config.toml"),
        "{note}"
    );
    assert_eq!(text_of_key(&rt, "settings-pattern-0-prefix"), "PROJ-");
    assert_eq!(
        text_of_key(&rt, "settings-pattern-0-template"),
        JIRA_TEMPLATE
    );
    assert_eq!(
        text_of_key(&rt, "settings-pattern-0-detail"),
        "PROJ-123 → https://jira.example.com/browse/PROJ-123"
    );
    assert!(rt.find("settings-pattern-1").is_none());
    assert!(rt.find("settings-pattern-card").is_none());

    // A template that cannot be used says so while it is typed, and is not stored.
    click_shown(&mut rt, "settings-pattern-add");
    assert!(field_has_focus(&rt, PATTERN_PREFIX_INPUT_KEY));
    type_pattern(&mut rt, "SRE-", "ftp://ops.example.com/<num>");
    let refused = "The URL template must be an absolute http or https URL.";
    assert!(text_of_key(&rt, "settings-pattern-message").contains(refused));
    click_shown(&mut rt, "settings-pattern-submit");
    assert_eq!(pattern_notice(&rt), (refused.to_string(), true));
    assert_eq!(stored_patterns(&rt).len(), 1);
    assert_eq!(rt.state.patterns_ui.prefix.text, "SRE-", "it stays");

    // One that can shows what it makes of a reference, and is stored at once.
    type_pattern(&mut rt, "SRE-", "https://ops.example.com/t/<num>");
    assert!(rt.find("settings-pattern-message").is_none());
    assert_eq!(
        text_of_key(&rt, "settings-pattern-preview"),
        "SRE-123 → https://ops.example.com/t/123"
    );
    click_shown(&mut rt, "settings-pattern-submit");
    assert_eq!(
        pattern_notice(&rt),
        (
            "Added pattern SRE- → https://ops.example.com/t/<num> (numeric).".to_string(),
            false
        )
    );
    assert_eq!(
        stored_patterns(&rt),
        [
            ("PROJ-".to_string(), JIRA_TEMPLATE.to_string(), false),
            (
                "SRE-".to_string(),
                "https://ops.example.com/t/<num>".to_string(),
                false
            ),
        ]
    );
    assert_eq!(text_of_key(&rt, "settings-pattern-1-prefix"), "SRE-");
    assert!(rt.find("settings-pattern-card").is_none());
    assert_eq!(
        focused_element(&rt).as_deref(),
        Some("settings-pattern-add")
    );

    // Edit puts the card in the row's place; storing it moves the review's links at once.
    assert_eq!(
        issue_url(&rt).as_deref(),
        Some("https://jira.example.com/browse/PROJ-1234")
    );
    click_shown(&mut rt, "settings-pattern-0-edit");
    assert!(rt.find("settings-pattern-0").is_none());
    assert_eq!(rt.state.patterns_ui.prefix.text, "PROJ-");
    assert_eq!(rt.state.patterns_ui.template.text, JIRA_TEMPLATE);
    assert_eq!(
        accessible(&rt, "settings-pattern-card").1,
        "Edit pattern PROJ-"
    );
    type_pattern(&mut rt, "PROJ-", TRACKER_TEMPLATE);
    click_shown(&mut rt, "settings-pattern-reference/segment1");
    click_shown(&mut rt, "settings-pattern-submit");
    assert_eq!(
        stored_patterns(&rt)[0],
        ("PROJ-".to_string(), TRACKER_TEMPLATE.to_string(), true)
    );
    assert_eq!(
        issue_url(&rt).as_deref(),
        Some("https://tracker.example.com/browse/PROJ-1234")
    );

    // Removing asks first, away from the button that asked: a double click only asks.
    click_shown(&mut rt, "settings-pattern-0-remove");
    assert_eq!(
        text_of_key(&rt, "settings-pattern-0-confirm-text"),
        "! Remove pattern PROJ- → https://tracker.example.com/browse/PROJ-<num> (alphanumeric)? \
         It is removed at once."
    );
    assert!(rt.find("settings-pattern-1-confirm").is_none());
    let asked_at = rt.find("settings-pattern-0-remove").unwrap();
    let answer_at = rt.find("settings-pattern-0-confirm-remove").unwrap();
    assert!(
        asked_at.0 - answer_at.0 > 300.0,
        "{asked_at:?} {answer_at:?}"
    );
    rt.pointer_down(asked_at.0, asked_at.1);
    rt.pointer_up(asked_at.0, asked_at.1);
    settle(&mut rt);
    assert_eq!(stored_patterns(&rt).len(), 2);
    click_shown(&mut rt, "settings-pattern-0-confirm-keep");
    assert!(rt.find("settings-pattern-0-confirm").is_none());
    assert_eq!(stored_patterns(&rt).len(), 2);

    click_shown(&mut rt, "settings-pattern-0-remove");
    click_shown(&mut rt, "settings-pattern-0-confirm-remove");
    assert_eq!(stored_patterns(&rt).len(), 1);
    assert_eq!(stored_patterns(&rt)[0].0, "SRE-");
    assert_eq!(
        pattern_notice(&rt).0,
        "Removed pattern PROJ- → https://tracker.example.com/browse/PROJ-<num> (alphanumeric). \
         It is kept in the add form: add it again to undo."
    );
    assert_ne!(
        issue_url(&rt).as_deref(),
        Some("https://tracker.example.com/browse/PROJ-1234")
    );
    // Add pattern has the removed one in it, as it was.
    click_shown(&mut rt, "settings-pattern-add");
    assert_eq!(rt.state.patterns_ui.prefix.text, "PROJ-");
    click_shown(&mut rt, "settings-pattern-submit");
    assert_eq!(
        stored_patterns(&rt)[0],
        ("PROJ-".to_string(), TRACKER_TEMPLATE.to_string(), true)
    );

    // The same prefix in another case: the card says what storing it replaces.
    click_shown(&mut rt, "settings-pattern-add");
    type_pattern(&mut rt, "sre-", "https://ops.example.com/o/<num>");
    assert!(
        text_of_key(&rt, "settings-pattern-message")
            .contains("This replaces the stored pattern SRE- → https://ops.example.com/t/<num>.")
    );
    click_shown(&mut rt, "settings-pattern-submit");
    assert_eq!(stored_patterns(&rt).len(), 2);
    assert_eq!(stored_patterns(&rt)[1].0, "sre-");

    // Cancel drops what was typed and stores nothing.
    click_shown(&mut rt, "settings-pattern-add");
    type_pattern(&mut rt, "TMP-", "https://tmp.example.com/<num>");
    click_shown(&mut rt, "settings-pattern-clear");
    assert!(rt.state.patterns_ui.prefix.text.is_empty());
    assert_eq!(stored_patterns(&rt).len(), 2);

    // A restart shows what was stored.
    let restarted = AppState::from_config(fx.config.clone(), false);
    assert_eq!(
        restarted.external.primary_issue.unwrap().url.as_deref(),
        Some("https://tracker.example.com/browse/PROJ-1234")
    );
}

#[test]
fn patterns_are_not_in_the_settings_file_and_no_reset_touches_them() {
    let fx = create_issue_fixture();
    let file = SettingsFile::missing();
    let mut rt = patterns_window(&fx, &file);
    assert!(rt.find("settings-nav-patterns-badge").is_none());
    assert!(rt.find("settings-reset-section-btn").is_none());
    rt.update(|s, _| s.ask_reset_section());
    settle(&mut rt);
    assert!(rt.find("settings-reset-dialog").is_none());
    click_shown(&mut rt, "settings-pattern-0-edit");
    click_shown(&mut rt, "settings-pattern-reference/segment1");
    click_shown(&mut rt, "settings-pattern-submit");
    assert!(!file.path.exists(), "a pattern is no setting");
    rt.update(|s, _| {
        s.change_setting(SettingId::ContextLines, |c| c.diff.context_lines = 7);
    });
    assert!(!file.text().contains("PROJ-"), "{}", file.text());

    // Another process changes the patterns while Settings is open: the page reads them again
    // when it is shown.
    let store = &rt.state.workspace.as_ref().unwrap().store;
    store
        .upsert_autolink(&Autolink {
            key_prefix: "SRE-".into(),
            url_template: "https://ops.example.com/t/<num>".into(),
            is_alphanumeric: false,
        })
        .unwrap();
    show(&mut rt, SettingsSection::Diff);
    click(&mut rt, "settings-nav-patterns");
    settle(&mut rt);
    assert_eq!(text_of_key(&rt, "settings-pattern-1-prefix"), "SRE-");

    for query in ["autolink", "issue", "tracker", "pattern", "jira", "link"] {
        search(&mut rt, query);
        for key in [
            "settings-pattern-0",
            "settings-pattern-1",
            "settings-pattern-add",
            "settings-patterns-import",
        ] {
            assert!(rt.find(key).is_some(), "{query}: {key}");
        }
        assert_eq!(text_of_key(&rt, "settings-nav-patterns-badge"), "4");
    }
    search(&mut rt, "sre-");
    assert!(rt.find("settings-pattern-1").is_some());
    assert!(rt.find("settings-pattern-0").is_none());
    search(&mut rt, "");
    click(&mut rt, "settings-modified-only");
    settle(&mut rt);
    assert!(rt.find("settings-pattern-0").is_none());

    // What was typed into the card and not stored is still there when Settings opens again.
    click(&mut rt, "settings-modified-only");
    settle(&mut rt);
    click_shown(&mut rt, "settings-pattern-add");
    type_pattern(&mut rt, "TMP-", "https://tmp.example.com/<num>");
    rt.update(|s, _| s.close_settings());
    settle(&mut rt);
    show(&mut rt, SettingsSection::Patterns);
    assert!(rt.find("settings-pattern-prefix-input").is_some());
    assert_eq!(rt.state.patterns_ui.prefix.text, "TMP-");
    assert_eq!(
        rt.state.patterns_ui.template.text,
        "https://tmp.example.com/<num>"
    );
    assert_eq!(stored_patterns(&rt).len(), 2);
    click_shown(&mut rt, "settings-pattern-submit");
    assert_eq!(stored_patterns(&rt).len(), 3);
    // A card nothing was typed into is closed.
    click_shown(&mut rt, "settings-pattern-add");
    rt.update(|s, _| s.close_settings());
    settle(&mut rt);
    show(&mut rt, SettingsSection::Patterns);
    assert!(rt.find("settings-pattern-prefix-input").is_none());
}

/// Calls of [`counting_fetch`]: how often the import asked in
/// `the_import_runs_only_when_its_button_is_pressed`, the only test that uses it.
static IMPORT_REQUESTS: AtomicUsize = AtomicUsize::new(0);

type Fetched = glintdiff_core::error::Result<(GitHubRepoRef, Vec<Autolink>)>;

/// Stands in for the request to GitHub: counts the call and answers with two patterns.
fn counting_fetch(remote: &str, _: &AppConfig) -> Fetched {
    IMPORT_REQUESTS.fetch_add(1, Ordering::SeqCst);
    assert_eq!(remote, "git@github.com:acme/widgets.git");
    Ok((
        GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            repo: "widgets".into(),
        },
        vec![
            Autolink {
                key_prefix: "PROJ-".into(),
                url_template: TRACKER_TEMPLATE.into(),
                is_alphanumeric: false,
            },
            Autolink {
                key_prefix: "TICKET-".into(),
                url_template: "https://tickets.example.com/t/<num>".into(),
                is_alphanumeric: true,
            },
        ],
    ))
}

/// Stands in for GitHub refusing someone who is not an admin of the repository.
fn refused_fetch(_: &str, _: &AppConfig) -> Fetched {
    Err(glintdiff_core::error::CoreError::AutolinkImport {
        reason: "reading autolinks needs admin access to acme/widgets on GitHub".into(),
        cli_hint: "ask an admin to run `gh api repos/acme/widgets/autolinks`".into(),
    })
}

/// Waits for the import's background thread and applies its result.
fn finish_import(rt: &mut Runtime<AppState>) {
    for _ in 0..2000 {
        settle(rt);
        if !rt.state.importing_patterns() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("the import did not finish");
}

#[test]
fn the_import_runs_only_when_its_button_is_pressed() {
    let fx = create_issue_fixture();
    let mut state = start(&fx, &SettingsFile::missing());
    state.patterns_ui.fetcher = counting_fetch;
    let mut rt = window_at(state, SettingsSection::Patterns);
    click_shown(&mut rt, "settings-pattern-add");
    type_pattern(&mut rt, "SRE-", "https://ops.example.com/t/<num>");
    click_shown(&mut rt, "settings-pattern-submit");
    show(&mut rt, SettingsSection::Providers);
    show(&mut rt, SettingsSection::Patterns);
    assert_eq!(IMPORT_REQUESTS.load(Ordering::SeqCst), 0);
    assert!(!rt.state.patterns_ui.form.importing);

    // Pressed, it runs once in the background, and what it brought is merged.
    rt.update(|s, _| {
        s.start_pattern_import();
        assert!(s.patterns_ui.form.importing);
        s.start_pattern_import();
    });
    finish_import(&mut rt);
    assert_eq!(IMPORT_REQUESTS.load(Ordering::SeqCst), 1);
    assert_eq!(
        pattern_notice(&rt),
        (
            "Imported 2 patterns from acme/widgets on GitHub: 1 added, 1 updated, 0 unchanged."
                .to_string(),
            false
        )
    );
    let prefixes: Vec<String> = stored_patterns(&rt).into_iter().map(|p| p.0).collect();
    assert_eq!(prefixes, ["PROJ-", "SRE-", "TICKET-"]);
    assert_eq!(text_of_key(&rt, "settings-pattern-2-prefix"), "TICKET-");
    assert_eq!(
        issue_url(&rt).as_deref(),
        Some("https://tracker.example.com/browse/PROJ-1234")
    );

    // No admin access: said in plain words on the page, nothing changed.
    let before = stored_patterns(&rt);
    rt.update(|s, _| s.patterns_ui.fetcher = refused_fetch);
    click_shown(&mut rt, "settings-patterns-import-btn");
    finish_import(&mut rt);
    let said = "Nothing was imported: reading autolinks needs admin access to acme/widgets on \
                GitHub. Patterns can be added here by hand.";
    assert_eq!(pattern_notice(&rt), (said.to_string(), true));
    assert!(text_of_key(&rt, "settings-patterns-notice").contains(said));
    assert_eq!(stored_patterns(&rt), before);
}

/// GitHub answers, and the repository has none.
fn empty_fetch(_: &str, _: &AppConfig) -> Fetched {
    let repo = GitHubRepoRef {
        host: "github.com".into(),
        owner: "acme".into(),
        repo: "widgets".into(),
    };
    Ok((repo, Vec::new()))
}

#[test]
fn the_import_says_from_where_and_finding_nothing_is_no_success() {
    let fx = create_issue_fixture();
    let mut state = start(&fx, &SettingsFile::missing());
    state.patterns_ui.fetcher = empty_fetch;
    let mut rt = window_at(state, SettingsSection::Patterns);
    let from = "Import from acme/widgets on GitHub";
    assert_eq!(text_of_key(&rt, "settings-patterns-import-title"), from);
    assert_eq!(accessible(&rt, "settings-patterns-import-btn").1, from);

    click_shown(&mut rt, "settings-patterns-import-btn");
    finish_import(&mut rt);
    // The sentence alone: no tick, and not the colour of one.
    assert_eq!(
        text_of_key(&rt, "settings-patterns-notice"),
        "acme/widgets has no autolink references on GitHub, so nothing was imported."
    );
    let notice = rt.state.patterns_ui.form.notice.as_ref().unwrap();
    assert_eq!(notice.kind, NoticeKind::Unchanged);
}

#[test]
fn without_a_repository_the_page_offers_to_open_one() {
    let fx = create_fixture();
    let mut state = start(&fx, &SettingsFile::missing());
    state.no_repository_scene();
    let mut rt = window_at(state, SettingsSection::Patterns);
    assert!(text_of_key(&rt, "settings-patterns-none-open").starts_with("No repository is open."));
    assert!(rt.find("settings-patterns-scope").is_none());
    click_shown(&mut rt, "settings-patterns-open-repository");
    settle(&mut rt);
    assert!(rt.state.open_pr.open, "the list to open one from");
    // Put away again, the page is as it was.
    rt.update(|s, _| s.close_open_pull_request());
    settle(&mut rt);
    assert!(rt.find("settings-patterns-none-open").is_some());
}

#[test]
fn an_import_from_a_remote_that_is_not_on_github_is_refused_without_a_request() {
    // No remote at all: not offered, and refused on the spot, no thread is started.
    let fx = create_fixture();
    let mut rt = patterns_window(&fx, &SettingsFile::missing());
    assert!(rt.find("settings-patterns-empty").is_some());
    assert!(rt.find("settings-patterns-import").is_none());
    let folder = rt.state.config.repo_path.file_name().unwrap();
    let only_for = format!("Only for {}: ", folder.to_string_lossy());
    assert!(text_of_key(&rt, "settings-patterns-scope").starts_with(&only_for));
    rt.update(|s, _| s.start_pattern_import());
    settle(&mut rt);
    assert_eq!(
        pattern_notice(&rt),
        (
            "Nothing was imported: this repository has no Git remote to import autolinks from. \
             Patterns can be added here by hand."
                .to_string(),
            true
        )
    );
    assert!(!rt.state.importing_patterns());

    // A remote on another host: the real fetch refuses it before any request is made.
    let remote = "https://gitlab.example.com/acme/widgets.git";
    let out = Command::new("git")
        .args(["remote", "add", "origin", remote])
        .current_dir(&fx.config.repo_path)
        .output()
        .expect("git");
    assert!(out.status.success());
    let mut rt = patterns_window(&fx, &SettingsFile::missing());
    assert!(rt.find("settings-patterns-import").is_none());
    rt.update(|s, _| s.start_pattern_import());
    finish_import(&mut rt);
    let (text, is_error) = pattern_notice(&rt);
    assert!(is_error);
    assert!(
        text.starts_with("Nothing was imported: the Git remote")
            && text.contains("is not on GitHub")
            && text.ends_with("Patterns can be added here by hand.")
            && !text.contains("glintdiff autolink"),
        "{text}"
    );
    assert!(stored_patterns(&rt).is_empty());
}

// ----- Comment labels --------------------------------------------------------------------------

/// `praise`, as someone wrote it into their file.
const PRAISE: &str = "[[comments.labels]]\nname = \"praise\" # mine\nicon = \"star\"\n";

fn labels_window(fx: &Fixture, file: &SettingsFile) -> Runtime<AppState> {
    window_at(start(fx, file), SettingsSection::Comments)
}

fn custom_label_names(rt: &Runtime<AppState>) -> Vec<String> {
    glintdiff_core::comment_label_settings::rows(&rt.state.app_config.comments.labels)
        .into_iter()
        .skip(SystemLabel::ALL.len())
        .map(|row| row.name)
        .collect()
}

#[test]
fn the_built_in_labels_have_no_actions_and_cannot_be_changed() {
    let fx = create_fixture();
    let file = SettingsFile::new(PRAISE);
    let mut rt = labels_window(&fx, &file);
    for label in SystemLabel::ALL {
        let key = format!("settings-label-{}", label.as_str());
        assert!(rt.find(&key).is_some(), "{key}");
        for action in ["edit", "remove", "up", "down", "blocking"] {
            assert!(
                rt.find(&format!("{key}-{action}")).is_none(),
                "{key}-{action}"
            );
        }
    }
    assert_eq!(text_of_key(&rt, "settings-label-entry-0-name"), "Praise");
    assert!(rt.find("settings-label-entry-0-remove").is_some());
    assert!(rt.find("settings-label-entry-0-edit").is_some());

    // Asked anyway, the form refuses and says so.
    let saved = rt.state.app_config.comments.clone();
    let nit = LabelRowId::System(SystemLabel::Nit);
    rt.update(|s, _| s.remove_comment_label(nit));
    settle(&mut rt);
    assert_eq!(
        text_of_key(&rt, "settings-labels-notice"),
        "✗ Nit is a built-in label and cannot be removed."
    );
    rt.update(|s, _| {
        s.edit_comment_label(nit);
        s.move_comment_label(nit, 1);
        s.set_comment_label_blocking(nit, true);
    });
    settle(&mut rt);
    assert!(!rt.state.settings.label_card);
    assert_eq!(rt.state.app_config.comments, saved);
    assert_eq!(file.text(), PRAISE);
}

#[test]
fn a_label_is_added_moved_and_removed_and_the_composer_offers_it_at_once() {
    let fx = create_fixture();
    let file = SettingsFile::new(PRAISE);
    let mut rt = labels_window(&fx, &file);

    // A name the rules refuse is said while it is typed, and Enter adds nothing.
    click_shown(&mut rt, "settings-label-add");
    assert!(field_has_focus(&rt, LABEL_NAME_INPUT_KEY));
    type_keys(&mut rt, "nit");
    let refused = "nit is a built-in label: pick another name.";
    assert!(text_of_key(&rt, "settings-label-message").contains(refused));
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(custom_label_names(&rt), ["praise"]);
    assert!(rt.state.settings.label_card);

    // The card shows what a comment with it says where it is sent.
    retype(&mut rt, LABEL_NAME_INPUT_KEY, "security");
    let flag = glintdiff_core::comment_label_settings::ICON_CHOICES
        .iter()
        .position(|icon| *icon == LabelIcon::Flag)
        .unwrap();
    click_shown(&mut rt, &format!("settings-label-icon-{flag}"));
    click_shown(&mut rt, "settings-label-blocking");
    assert!(
        drawn_text(&rt).contains("security: "),
        "{}",
        drawn_text(&rt)
    );
    click_shown(&mut rt, "settings-label-submit");
    assert_eq!(custom_label_names(&rt), ["praise", "security"]);
    assert_eq!(
        text_of_key(&rt, "settings-label-entry-1-summary"),
        "Sent as “security: …”, and blocks unless a comment says otherwise."
    );
    assert!(rt.find("settings-label-card").is_none());

    // ↑ moves it above praise, and the switch on praise makes that block.
    click_shown(&mut rt, "settings-label-entry-1-up");
    assert_eq!(custom_label_names(&rt), ["security", "praise"]);
    click_shown(&mut rt, "settings-label-entry-1-blocking");
    let config = file.config();
    assert_eq!(config.comments, rt.state.app_config.comments);
    assert!(
        LabelSet::from_config(&config.comments.labels)
            .0
            .default_blocking("praise")
    );

    // Remove takes it out at once, and Undo brings it back as it was.
    let before = rt.state.app_config.comments.clone();
    click_shown(&mut rt, "settings-label-entry-0-remove");
    assert_eq!(custom_label_names(&rt), ["praise"]);
    assert!(!file.text().contains("security"), "{}", file.text());
    click_shown(&mut rt, "settings-undo");
    assert_eq!(rt.state.app_config.comments, before);
    assert_eq!(file.config().comments, before);
    assert!(rt.find("settings-undo").is_none());

    // The composer offers them in that order, without a restart.
    window_key(&mut rt, Key::Escape, plain());
    rt.update(|s, _| s.close_settings());
    settle(&mut rt);
    window_key(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    assert!(rt.state.composer_open);
    let names: Vec<String> = ["comment", "security", "praise"]
        .iter()
        .map(|l| text_of_key(&rt, &format!("{}-label", crate::views::composer_tag_key(l))))
        .collect();
    assert_eq!(names, ["Comment", "Security", "Praise"]);
}

#[test]
fn an_undo_is_offered_only_while_the_list_is_as_the_removal_left_it() {
    let fx = create_fixture();
    let file = SettingsFile::new(
        "[[comments.labels]]\nname = \"praise\"\n\n[[comments.labels]]\nname = \"idea\"\n",
    );
    let mut rt = labels_window(&fx, &file);
    click_shown(&mut rt, "settings-label-entry-0-remove");
    assert!(rt.find("settings-undo").is_some());
    click_shown(&mut rt, "settings-label-entry-0-blocking");
    assert!(rt.find("settings-undo").is_none());
    rt.update(|s, _| {
        s.undo_setting_removal();
    });
    assert_eq!(custom_label_names(&rt), ["idea"]);

    // Reset of the row takes all of them, and can be undone too.
    click_shown(&mut rt, "settings-labels-list-reset");
    assert!(rt.find("settings-labels-list-empty").is_some());
    assert!(!file.text().contains("labels"), "{}", file.text());
    click_shown(&mut rt, "settings-undo");
    assert_eq!(custom_label_names(&rt), ["idea"]);
}

// ----- Views of the Review Queue ---------------------------------------------------------------

/// What the terminal app's test of the same steps saves: the built-in views kept, Security
/// added and moved above Mine, and Mine removed.
const EDITED_VIEWS_TOML: &str = r#"[[review_queue.views]]
name = "Needs review"
query = "review-requested:@me"

[[review_queue.views]]
name = "Re-review"
query = "re-review:yes"

[[review_queue.views]]
name = "No open threads"
query = "review-requested:@me threads:resolved"

[[review_queue.views]]
name = "Has local drafts"
query = "in:queue local:drafts"

[[review_queue.views]]
name = "Security"
query = "org:acme label:security"

[[review_queue.views]]
name = "Snoozed"
query = "is:snoozed"
"#;

const EDITED_VIEWS: [&str; 6] = [
    "Needs review",
    "Re-review",
    "No open threads",
    "Has local drafts",
    "Security",
    "Snoozed",
];

fn view_names(rt: &Runtime<AppState>) -> Vec<String> {
    glintdiff_core::review_queue::view_settings::rows(&rt.state.app_config.review_queue.views)
        .into_iter()
        .map(|row| row.name)
        .collect()
}

fn views_window(fx: &Fixture, file: &SettingsFile) -> Runtime<AppState> {
    window_at(start(fx, file), SettingsSection::QueueViews)
}

#[test]
fn views_start_from_the_built_in_ones_and_the_queue_follows_each_change() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = views_window(&fx, &file);
    assert_eq!(text_of_key(&rt, "settings-views-builtin"), BUILTIN_NOTE);
    assert_eq!(text_of_key(&rt, "settings-view-4-summary"), "custom search");
    assert!(rt.find("settings-views-restore").is_none());

    // A name that is taken is said while it is typed.
    click_shown(&mut rt, "settings-view-add");
    assert!(field_has_focus(&rt, VIEW_NAME_INPUT_KEY));
    type_keys(&mut rt, "Mine");
    assert!(
        text_of_key(&rt, "settings-view-message").contains("There is a view called Mine already.")
    );
    // A query that cannot be read: the sentence, and the term it is about marked.
    retype(&mut rt, VIEW_NAME_INPUT_KEY, "Security");
    retype(&mut rt, VIEW_QUERY_INPUT_KEY, "org:acme milestone:q4");
    assert_eq!(
        text_of_key(&rt, "settings-view-query-marked"),
        "org:acme milestone:q4"
    );
    assert!(
        text_of_key(&rt, VIEW_QUERY_CHECK_KEY)
            .contains("\"milestone:\" is not a filter GlintDiff knows.")
    );
    click_shown(&mut rt, "settings-view-submit");
    assert!(rt.state.app_config.review_queue.views.is_empty());
    assert!(!file.path.exists());

    // A custom search says so as it is typed, and is added after the built-in ones.
    retype(&mut rt, VIEW_QUERY_INPUT_KEY, "org:acme label:security");
    assert_eq!(text_of_key(&rt, VIEW_QUERY_CHECK_KEY), CUSTOM_SEARCH_NOTE);
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(view_names(&rt).len(), 7);
    assert!(!rt.state.settings.view_card);

    // ↑ twice moves it above Snoozed and Mine, and Remove on Mine removes that.
    click_shown(&mut rt, "settings-view-6-up");
    click_shown(&mut rt, "settings-view-5-up");
    click_shown(&mut rt, "settings-view-5-remove");
    assert_eq!(view_names(&rt), EDITED_VIEWS);
    assert_eq!(file.text(), EDITED_VIEWS_TOML);
    let tabs: Vec<&str> = rt
        .state
        .queue
        .views()
        .iter()
        .map(|(view, _)| view.name.as_str())
        .collect();
    assert_eq!(tabs, EDITED_VIEWS);

    // The built-in ones again, and back.
    click_shown(&mut rt, "settings-views-restore");
    assert!(rt.state.app_config.review_queue.views.is_empty());
    assert!(!file.text().contains("views"), "{}", file.text());
    assert!(
        text_of_key(&rt, "settings-views-notice").contains("Restored the built-in views."),
        "{}",
        text_of_key(&rt, "settings-views-notice")
    );
    click_shown(&mut rt, "settings-undo");
    assert_eq!(view_names(&rt), EDITED_VIEWS);
    assert_eq!(file.text(), EDITED_VIEWS_TOML);
}

#[test]
fn removing_the_last_view_brings_the_built_in_ones_back() {
    let fx = create_fixture();
    let mine = "[[review_queue.views]]\nname = \"Mine\"\nquery = \"author:@me\"\n";
    let file = SettingsFile::new(mine);
    let mut rt = views_window(&fx, &file);
    assert!(rt.find("settings-views-builtin").is_none());

    // The card of a view that is removed goes with it.
    rt.update(|s, _| {
        s.edit_queue_view(0);
        assert_eq!(s.settings.view_name.text, "Mine");
        s.remove_queue_view(0);
        assert!(!s.settings.view_card && s.settings.view_name.text.is_empty());
    });
    settle(&mut rt);
    assert!(rt.state.app_config.review_queue.views.is_empty());
    assert!(
        text_of_key(&rt, "settings-views-notice")
            .contains("Removed view Mine. It was the last one, so the built-in views are back.")
    );
    click_shown(&mut rt, "settings-undo");
    assert_eq!(view_names(&rt), ["Mine"]);
    click_shown(&mut rt, "settings-views-list-reset");
    assert!(rt.state.app_config.review_queue.views.is_empty());
    assert!(!file.text().contains("Mine"), "{}", file.text());
}

#[test]
fn the_view_home_opens_on_is_chosen_and_follows_its_view() {
    let fx = create_fixture();
    // The two keys Home had before are still in the file.
    let file = SettingsFile::new(
        "[review_queue]\nenabled = true\nhome_suggestions = false\nhome_filter = \"ci:passing\"\n",
    );
    let warnings = glintdiff_core::config::review_queue_startup_warnings(&file.config());
    assert!(warnings.is_empty());
    let state = start(&fx, &file);
    assert_eq!(state.status_message, None);
    let mut rt = window_at(state, SettingsSection::QueueViews);
    assert!(!drawn_text(&rt).contains("Suggested reviews"));
    assert!(
        drawn_text(&rt).contains("First view (Needs review)"),
        "{}",
        drawn_text(&rt)
    );

    // Chosen from the list, with the keyboard.
    rt.update(|_, tx| tx.focus(format!("{HOME_VIEW_SELECT_KEY}-trigger"), true));
    settle(&mut rt);
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    window_key(&mut rt, Key::Down, plain());
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(file.config().review_queue.home_view, "Needs review");
    rt.update(|s, _| s.choose_home_view("Mine"));

    // Renaming the view takes the setting along; removing it lets go of it, and Undo brings
    // both back.
    let mine = view_names(&rt).iter().position(|n| n == "Mine").unwrap();
    rt.update(|s, _| {
        s.edit_queue_view(mine);
        s.settings.view_name = rune::TextEdit::new("My changes");
        s.submit_queue_view();
    });
    assert_eq!(file.config().review_queue.home_view, "My changes");
    rt.update(|s, _| s.remove_queue_view(mine));
    assert_eq!(file.config().review_queue.home_view, "");
    rt.update(|s, _| {
        s.undo_setting_removal();
    });
    assert_eq!(file.config().review_queue.home_view, "My changes");

    // The old keys are as they were written, and Home opens on the view.
    rt.update(|s, _| s.choose_home_view("Snoozed"));
    let text = file.text();
    assert!(text.contains("home_view = \"Snoozed\""), "{text}");
    assert!(text.contains("home_suggestions = false"), "{text}");
    assert!(text.contains("home_filter = \"ci:passing\""), "{text}");
    rt.update(|s, _| {
        s.close_settings();
        s.toggle_home();
    });
    let at = rt.state.queue.view_index();
    assert_eq!(rt.state.queue.views()[at].0.name, "Snoozed");
}
