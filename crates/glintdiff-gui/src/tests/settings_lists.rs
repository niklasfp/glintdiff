//! What Settings edits in rows: comment labels and queue views, which are settings and apply at
//! once, and issue links, of which the ones of the open repository are not in `config.toml`.

use super::settings::{SettingsFile, retype, search, show, start, window_at};
use super::*;
use crate::settings::labels::LABEL_NAME_INPUT_KEY;
use crate::settings::patterns::PATTERN_PREFIX_INPUT_KEY;
use crate::settings::views::{
    HOME_VIEW_SELECT_KEY, VIEW_NAME_INPUT_KEY, VIEW_QUERY_CHECK_KEY, VIEW_QUERY_INPUT_KEY,
};
use crate::settings::{SETTINGS_CONTENT_KEY, SettingsSection};
use glintdiff_core::autolinks::Autolink;
use glintdiff_core::comment_label_settings::LabelRowId;
use glintdiff_core::comment_labels::LabelIcon;
use glintdiff_core::review_queue::view_settings::{BUILTIN_NOTE, CUSTOM_SEARCH_NOTE};
use glintdiff_core::settings_changes::SettingId;

// ----- Issue links -----------------------------------------------------------------------------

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
    let shown = drawn_text(&rt);
    assert!(
        shown.contains("acme/widgets") && !shown.contains("Save") && !shown.contains("resets"),
        "{shown}"
    );
    assert_eq!(
        text_of_key(&rt, "settings-pattern-repository-0-prefix"),
        "PROJ-"
    );
    assert_eq!(
        text_of_key(&rt, "settings-pattern-repository-0-template"),
        JIRA_TEMPLATE
    );
    assert_eq!(
        text_of_key(&rt, "settings-pattern-repository-0-detail"),
        "PROJ-123 → https://jira.example.com/browse/PROJ-123"
    );
    assert!(rt.find("settings-pattern-repository-1").is_none());
    assert!(rt.find("settings-pattern-card").is_none());

    // A template that cannot be used says so while it is typed, and is not stored.
    click_shown(&mut rt, "settings-pattern-add-repository");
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
    assert_eq!(
        text_of_key(&rt, "settings-pattern-repository-1-prefix"),
        "SRE-"
    );
    assert!(rt.find("settings-pattern-card").is_none());
    assert_eq!(
        focused_element(&rt).as_deref(),
        Some("settings-pattern-add-repository")
    );

    // Edit puts the card in the row's place; storing it moves the review's links at once.
    assert_eq!(
        issue_url(&rt).as_deref(),
        Some("https://jira.example.com/browse/PROJ-1234")
    );
    click_shown(&mut rt, "settings-pattern-repository-0-edit");
    assert!(rt.find("settings-pattern-repository-0").is_none());
    assert_eq!(rt.state.patterns_ui.prefix.text, "PROJ-");
    assert_eq!(rt.state.patterns_ui.template.text, JIRA_TEMPLATE);
    assert_eq!(
        accessible(&rt, "settings-pattern-card").1,
        "Edit pattern PROJ- for acme/widgets"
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
    click_shown(&mut rt, "settings-pattern-repository-0-remove");
    assert_eq!(
        text_of_key(&rt, "settings-pattern-repository-0-confirm-text"),
        "! Remove pattern PROJ- → https://tracker.example.com/browse/PROJ-<num> (alphanumeric)? \
         It is removed at once."
    );
    assert!(rt.find("settings-pattern-repository-1-confirm").is_none());
    let asked_at = rt.find("settings-pattern-repository-0-remove").unwrap();
    let answer_at = rt
        .find("settings-pattern-repository-0-confirm-remove")
        .unwrap();
    assert!(
        asked_at.0 - answer_at.0 > 300.0,
        "{asked_at:?} {answer_at:?}"
    );
    rt.pointer_down(asked_at.0, asked_at.1);
    rt.pointer_up(asked_at.0, asked_at.1);
    settle(&mut rt);
    assert_eq!(stored_patterns(&rt).len(), 2);
    click_shown(&mut rt, "settings-pattern-repository-0-confirm-keep");
    assert!(rt.find("settings-pattern-repository-0-confirm").is_none());
    assert_eq!(stored_patterns(&rt).len(), 2);

    click_shown(&mut rt, "settings-pattern-repository-0-remove");
    click_shown(&mut rt, "settings-pattern-repository-0-confirm-remove");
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
    click_shown(&mut rt, "settings-pattern-add-repository");
    assert_eq!(rt.state.patterns_ui.prefix.text, "PROJ-");
    click_shown(&mut rt, "settings-pattern-submit");
    assert_eq!(
        stored_patterns(&rt)[0],
        ("PROJ-".to_string(), TRACKER_TEMPLATE.to_string(), true)
    );

    // The same prefix in another case: the card says what storing it replaces.
    click_shown(&mut rt, "settings-pattern-add-repository");
    type_pattern(&mut rt, "sre-", "https://ops.example.com/o/<num>");
    assert!(
        text_of_key(&rt, "settings-pattern-message")
            .contains("This replaces the stored pattern SRE- → https://ops.example.com/t/<num>.")
    );
    click_shown(&mut rt, "settings-pattern-submit");
    assert_eq!(stored_patterns(&rt).len(), 2);
    assert_eq!(stored_patterns(&rt)[1].0, "sre-");

    // Cancel drops what was typed and stores nothing.
    click_shown(&mut rt, "settings-pattern-add-repository");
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
fn patterns_of_the_repository_are_not_in_the_settings_file_and_no_reset_touches_them() {
    let fx = create_issue_fixture();
    let file = SettingsFile::missing();
    let mut rt = patterns_window(&fx, &file);
    assert!(rt.find("settings-nav-patterns-badge").is_none());
    assert!(rt.find("settings-reset-section-btn").is_none());
    click_shown(&mut rt, "settings-pattern-repository-0-edit");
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
    assert_eq!(
        text_of_key(&rt, "settings-pattern-repository-1-prefix"),
        "SRE-"
    );

    for query in ["autolink", "issue", "tracker", "pattern", "jira", "link"] {
        search(&mut rt, query);
        for key in [
            "settings-pattern-repository-0",
            "settings-pattern-repository-1",
            "settings-pattern-add-repository",
            "settings-links-all",
            "settings-links-from-host",
            "settings-links-host",
        ] {
            assert!(rt.find(key).is_some(), "{query}: {key}");
        }
        assert_eq!(text_of_key(&rt, "settings-nav-patterns-badge"), "4");
    }
    search(&mut rt, "sre-");
    assert!(rt.find("settings-pattern-repository-1").is_some());
    assert!(rt.find("settings-links-all").is_none());
    search(&mut rt, "");

    // Both settings of the page are reset, and the patterns of the repository stay.
    rt.update(|s, _| {
        s.change_setting(SettingId::IssueLinkPatterns, |c| {
            c.issue_links.store(&link("OPS-", "ops")).unwrap();
        });
        s.change_setting(SettingId::IssueLinksFromHost, |c| {
            c.issue_links.from_host = false;
        });
    });
    settle(&mut rt);
    assert!(file.text().contains("OPS-"));
    assert_eq!(text_of_key(&rt, "settings-nav-patterns-badge"), "2");
    click_shown(&mut rt, "settings-reset-section-btn");
    assert!(
        text_of_key(&rt, "settings-reset-note")
            .contains("The patterns of the open repository stay.")
    );
    click(&mut rt, "settings-reset-confirm");
    settle(&mut rt);
    assert!(rt.state.app_config.issue_links.is_default());
    let text = file.text();
    assert!(
        !text.contains("OPS-") && !text.contains("from_host"),
        "{text}"
    );
    assert_eq!(stored_patterns(&rt).len(), 2);

    click(&mut rt, "settings-modified-only");
    settle(&mut rt);
    assert!(rt.find("settings-pattern-repository-0").is_none());

    // What was typed into the card and not stored is still there when Settings opens again.
    click(&mut rt, "settings-modified-only");
    settle(&mut rt);
    click_shown(&mut rt, "settings-pattern-add-repository");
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
    click_shown(&mut rt, "settings-pattern-add-repository");
    rt.update(|s, _| s.close_settings());
    settle(&mut rt);
    show(&mut rt, SettingsSection::Patterns);
    assert!(rt.find("settings-pattern-prefix-input").is_none());
}

/// `prefix` leading to `<host>.example.com`, for numbers.
fn link(prefix: &str, host: &str) -> Autolink {
    Autolink {
        key_prefix: prefix.into(),
        url_template: format!("https://{host}.example.com/<num>"),
        is_alphanumeric: false,
    }
}

const JIRA_EVERYWHERE: &str = "# mine\n[issue_links]\npatterns = [\n    { key_prefix = \"PROJ-\", \
     url_template = \"https://everywhere.example.com/<num>\" }, # all of them\n]\n";

#[test]
fn a_pattern_for_all_repositories_links_in_every_one_and_is_changed_in_the_file() {
    // One repository has a pattern of its own with the prefix, the other has none.
    let own = create_issue_fixture();
    let other = create_issue_fixture();
    let ws = glintdiff_core::ReviewWorkspace::open(
        &other.config.repo_path,
        None,
        DiffTarget::BranchAndWorkingTree,
    )
    .unwrap();
    ws.store.take_autolink("PROJ-").unwrap();
    let file = SettingsFile::new(JIRA_EVERYWHERE);
    let own = window_at(start(&own, &file), SettingsSection::Patterns);
    assert_eq!(
        issue_url(&own).as_deref(),
        Some("https://jira.example.com/browse/PROJ-1234")
    );
    assert!(
        text_of_key(&own, "settings-pattern-all-0-detail")
            .contains("Not used here: this repository has a pattern of its own with this prefix.")
    );
    let mut rt = window_at(start(&other, &file), SettingsSection::Patterns);
    assert_eq!(
        issue_url(&rt).as_deref(),
        Some("https://everywhere.example.com/1234")
    );
    assert_eq!(
        text_of_key(&rt, "settings-pattern-all-0-detail"),
        "PROJ-123 → https://everywhere.example.com/123"
    );

    // Added to: the review's links and the file follow at once, and the file keeps the rest.
    click_shown(&mut rt, "settings-pattern-add-all");
    assert_eq!(
        accessible(&rt, "settings-pattern-card").1,
        "Add a pattern for all repositories"
    );
    type_pattern(&mut rt, "SRE-", "https://ops.example.com/t/<num>");
    click_shown(&mut rt, "settings-pattern-submit");
    assert!(rt.find("settings-pattern-card").is_none());
    assert_eq!(
        focused_element(&rt).as_deref(),
        Some("settings-pattern-add-all")
    );
    assert_eq!(rt.state.external.links.links_in_text("SRE-7").len(), 1);
    assert!(stored_patterns(&rt).is_empty(), "nothing in the repository");
    let text = file.text();
    assert!(
        text.starts_with("# mine\n") && text.contains("# all of them") && text.contains("SRE-"),
        "{text}"
    );
    assert_eq!(text_of_key(&rt, "settings-nav-patterns-badge"), "1");

    // Edited where it is listed.
    click_shown(&mut rt, "settings-pattern-all-0-edit");
    assert!(rt.find("settings-pattern-all-0").is_none());
    type_pattern(&mut rt, "PROJ-", TRACKER_TEMPLATE);
    click_shown(&mut rt, "settings-pattern-submit");
    let moved = Some("https://tracker.example.com/browse/PROJ-1234");
    assert_eq!(issue_url(&rt).as_deref(), moved);

    // Removed without a question, since it can be undone.
    click_shown(&mut rt, "settings-pattern-all-0-remove");
    assert_ne!(issue_url(&rt).as_deref(), moved);
    assert!(!file.text().contains("PROJ-"), "{}", file.text());
    assert!(
        text_of_key(&rt, "settings-links-all-notice").contains("Removed pattern PROJ-"),
        "{}",
        text_of_key(&rt, "settings-links-all-notice")
    );
    click_shown(&mut rt, "settings-undo");
    assert_eq!(issue_url(&rt).as_deref(), moved);
    assert!(file.text().contains("PROJ-"));
    assert_eq!(
        focused_element(&rt).as_deref(),
        Some("settings-pattern-add-all")
    );

    // Somebody else changes the file: the review's links follow it when it is read again.
    std::fs::write(&file.path, JIRA_EVERYWHERE).unwrap();
    rt.update(|s, _| s.read_settings_file());
    settle(&mut rt);
    assert_eq!(
        issue_url(&rt).as_deref(),
        Some("https://everywhere.example.com/1234")
    );
}

#[test]
fn the_page_lists_what_the_host_has_and_which_pattern_is_not_used() {
    use glintdiff_core::issue_links::LinkPatterns;
    use glintdiff_core::providers::{SyncReport, hosted_repository};

    let fx = create_issue_fixture();
    let mut rt = patterns_window(&fx, &SettingsFile::missing());
    // Opening the repository and the page asked no host.
    let status = |rt: &Runtime<AppState>| text_of_key(rt, "settings-links-host-about");
    assert_eq!(
        status(&rt),
        "The host has not been asked yet: the next sync reads its patterns."
    );
    assert_eq!(
        text_of_key(&rt, "settings-links-host-title"),
        "From the host"
    );
    assert!(rt.state.activities().is_empty());

    // What a sync does when it is through, for a host by another name.
    let whole = |links| LinkPatterns::Read { links, cut: false };
    let synced = |rt: &mut Runtime<AppState>, said: LinkPatterns| {
        rt.update(|s, _| {
            let ws = s.workspace.as_ref().unwrap();
            let of = hosted_repository("git@github.com:acme/widgets.git").unwrap();
            let now = chrono::Utc::now();
            ws.store
                .store_host_patterns(&of, "Forge", "acme/widgets", &said, now)
                .unwrap();
            let context = ws
                .load_cached_external_context(&s.app_config.issue_links)
                .unwrap();
            let report = Box::new(SyncReport {
                context,
                ..SyncReport::default()
            });
            s.apply_worker_resp(crate::worker::WorkerResp::ExternalSynced { report });
        });
        settle(rt);
    };
    let read = whole(vec![link("PROJ-", "forge"), link("DOC-", "forge")]);
    synced(&mut rt, read);
    assert_eq!(text_of_key(&rt, "settings-links-host-title"), "From Forge");
    assert!(
        status(&rt).starts_with("Read from acme/widgets on Forge"),
        "{}",
        status(&rt)
    );
    assert!(
        text_of_key(&rt, "settings-pattern-host-1-detail")
            .contains("Not used here: this repository has a pattern of its own with this prefix.")
    );
    assert_eq!(
        text_of_key(&rt, "settings-pattern-host-0-detail"),
        "DOC-123 → https://forge.example.com/123"
    );
    // They are changed there.
    assert!(rt.find("settings-pattern-host-0-edit").is_none());
    assert!(rt.find("settings-pattern-host-0-remove").is_none());
    let links = |rt: &Runtime<AppState>| rt.state.external.links.links_in_text("DOC-7").len();
    assert_eq!(links(&rt), 1);

    // Switched off, none is listed and none links; on again, they are back without a sync.
    click_shown(&mut rt, "settings-links-from-host-control");
    assert!(status(&rt).contains("switched off"), "{}", status(&rt));
    assert!(rt.find("settings-pattern-host-0").is_none());
    assert_eq!(links(&rt), 0);
    click_shown(&mut rt, "settings-links-from-host-control");
    assert_eq!(links(&rt), 1);

    // Gone on the host, gone here.
    synced(&mut rt, whole(vec![link("PROJ-", "forge")]));
    assert_eq!(text_of_key(&rt, "settings-pattern-host-0-prefix"), "PROJ-");
    assert!(rt.find("settings-pattern-host-1").is_none());
    assert_eq!(links(&rt), 0);
}

#[test]
fn a_pattern_for_all_repositories_that_is_typed_stays_when_the_repository_goes() {
    let fx = create_issue_fixture();
    let mut rt = patterns_window(&fx, &SettingsFile::missing());
    // Typed for the repository, then wanted for all: the text goes along.
    click_shown(&mut rt, "settings-pattern-add-repository");
    type_pattern(&mut rt, "TMP-", "https://tmp.example.com/<num>");
    assert_eq!(rt.state.unsaved_drafts().len(), 1);
    click_shown(&mut rt, "settings-pattern-add-all");
    assert_eq!(rt.state.patterns_ui.prefix.text, "TMP-");
    assert!(rt.state.unsaved_drafts().is_empty(), "it is the window's");

    rt.update(|s, _| s.close_repository());
    settle(&mut rt);
    assert!(rt.state.workspace.is_none());
    show(&mut rt, SettingsSection::Patterns);
    assert!(rt.find("settings-links-none-open").is_some());
    assert_eq!(rt.state.patterns_ui.prefix.text, "TMP-");
    // It can be added with no repository open.
    click_shown(&mut rt, "settings-pattern-submit");
    assert_eq!(
        text_of_key(&rt, "settings-pattern-all-0-detail"),
        "TMP-123 → https://tmp.example.com/123"
    );
}

#[test]
fn without_a_repository_the_page_offers_to_open_one() {
    let fx = create_fixture();
    let mut state = start(&fx, &SettingsFile::missing());
    state.no_repository_scene();
    let mut rt = window_at(state, SettingsSection::Patterns);
    assert!(text_of_key(&rt, "settings-links-none-open").starts_with("No repository is open."));
    assert!(rt.find("settings-links-all").is_some());
    assert!(rt.find("settings-links-repository").is_none());
    click_shown(&mut rt, "settings-links-open-repository");
    settle(&mut rt);
    assert!(rt.state.open_pr.open, "the list to open one from");
    // Put away again, the page is as it was.
    rt.update(|s, _| s.close_open_pull_request());
    settle(&mut rt);
    assert!(rt.find("settings-links-none-open").is_some());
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
fn undo_is_brought_into_view_when_a_row_far_down_is_removed() {
    let fx = create_fixture();
    let mut text = String::new();
    for at in 0..60 {
        text.push_str(&format!(
            "[[issue_links.patterns]]\nkey_prefix = \"A{at}-\"\n\
             url_template = \"https://x.example.com/<num>\"\n\n"
        ));
    }
    for at in [0, 30, 59] {
        let file = SettingsFile::new(&text);
        let mut rt = patterns_window(&fx, &file);
        rt.update(|_, tx| tx.scroll_into_view(format!("row-settings-pattern-all-{at}")));
        settle(&mut rt);
        click_shown(&mut rt, &format!("settings-pattern-all-{at}-remove"));
        assert_eq!(file.config().issue_links.patterns.len(), 59);
        assert_eq!(focused_element(&rt).as_deref(), Some("settings-undo"));
        let [_, top, _, height] = rect_of_key(&rt, SETTINGS_CONTENT_KEY);
        let [_, y, _, h] = rect_of_key(&rt, "settings-undo");
        assert!(
            y >= top && y + h <= top + height,
            "{at}: {y} in {top}+{height}"
        );
    }
}

#[test]
fn a_host_is_not_asked_while_the_settings_cannot_be_read_and_that_is_no_change() {
    let fx = create_fixture();
    let damaged = "[issue_links\nfrom_host = false\n";
    let file = SettingsFile::new(damaged);
    let mut rt = patterns_window(&fx, &file);
    let host_says = |rt: &Runtime<AppState>| {
        let config = &rt.state.app_config.issue_links;
        rt.state
            .patterns_ui
            .form
            .host_status(config, &rt.state.clock)
    };
    let not_read = "The host is not asked for its patterns, and none counts, because the \
                    settings could not be read.";
    let drawn = drawn_text(&rt);
    assert!(!drawn.contains("changed from the default"), "{drawn}");
    assert!(!drawn.contains("Reset these"), "{drawn}");
    assert!(rt.find(crate::settings::FILE_PROBLEM_KEY).is_some());
    assert_eq!(host_says(&rt), not_read);

    // A change of something else reads nothing.
    assert!(
        rt.state
            .change_setting(SettingId::ContextLines, |c| c.diff.context_lines = 9)
    );
    settle(&mut rt);
    assert_eq!(host_says(&rt), not_read);

    // Once the file is read, it is the switch that counts.
    std::fs::write(&file.path, damaged.replace("links", "links]")).unwrap();
    click_shown(&mut rt, "settings-file-retry");
    assert!(host_says(&rt).contains("switched off"));
    assert!(drawn_text(&rt).contains("1 changed from the default"));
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

#[test]
fn a_thousand_patterns_of_the_host_build_only_the_rows_in_view() {
    use glintdiff_core::issue_links::{HostPatterns, HostSide};

    let fx = create_issue_fixture();
    let mut rt = patterns_window(&fx, &SettingsFile::missing());
    let key = |at: usize| format!("settings-pattern-host-{at}");
    let show = |rt: &mut Runtime<AppState>, prefix: &str| {
        let links = (0..1000).map(|at| link(&format!("{prefix}{at}-"), "forge"));
        let host = HostSide::Read(HostPatterns {
            host_name: "Forge".into(),
            repository: "acme/widgets".into(),
            links: links.collect(),
            read_at: Some(chrono::Utc::now()),
            ..HostPatterns::default()
        });
        rt.update(|s, _| {
            let form = &mut s.patterns_ui.form;
            form.set_repository("acme/widgets".into(), Vec::new(), host);
        });
        settle(rt);
    };
    show(&mut rt, "A");
    let built =
        |rt: &Runtime<AppState>| (0..1000).filter(|at| rt.find(&key(*at)).is_some()).count();
    assert!((1..60).contains(&built(&rt)), "{}", built(&rt));
    assert_eq!(text_of_key(&rt, "settings-pattern-host-0-prefix"), "A0-");

    // The last one is there once it is scrolled to.
    rt.update(|_, tx| tx.scroll_into_view("row-settings-pattern-host-999"));
    settle(&mut rt);
    assert_eq!(
        text_of_key(&rt, "settings-pattern-host-999-prefix"),
        "A999-"
    );
    assert!(built(&rt) < 60, "{}", built(&rt));

    // Others from the next sync take their place.
    show(&mut rt, "B");
    assert_eq!(
        text_of_key(&rt, "settings-pattern-host-999-prefix"),
        "B999-"
    );
}
