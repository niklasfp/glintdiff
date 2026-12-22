//! The views of the Review Queue: saved from Home with a filter, and edited in Settings.

use super::*;
use crate::review_queue_ui::{
    QUEUE_EDIT_VIEWS_KEY, QUEUE_SAVE_VIEW_CARD_KEY, QUEUE_SAVE_VIEW_KEY, QUEUE_SAVE_VIEW_NAME_KEY,
    QUEUE_SAVE_VIEW_NOTICE_KEY, QueueScene,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::settings::SettingsSection;
use crate::settings::views::{VIEW_NAME_INPUT_KEY, VIEW_QUERY_CHECK_KEY, VIEW_QUERY_INPUT_KEY};
use glintdiff_core::review_queue::QueueView;
use glintdiff_core::review_queue::view_settings::{
    BUILTIN_NOTE, CUSTOM_SEARCH_NOTE, SAVE_FILTER_FIRST,
};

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

fn view_names(rt: &Runtime<AppState>) -> Vec<String> {
    glintdiff_core::review_queue::view_settings::rows(&rt.state.settings.draft.review_queue.views)
        .into_iter()
        .map(|row| row.name)
        .collect()
}

#[test]
fn settings_views_start_from_the_builtins_and_a_save_writes_the_edited_list() {
    let fx = create_fixture();
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let mut state = app_without_cli_theme(&fx, glintdiff_core::config::AppConfig::default());
    state.settings.config_path_override = Some(cfg_path.clone());
    let mut rt = window_runtime(state);
    rt.update(|s, _| s.open_settings());
    settle(&mut rt);
    click(&mut rt, "settings-nav-views");
    settle(&mut rt);
    assert_eq!(rt.state.settings.section, SettingsSection::QueueViews);
    assert_eq!(text_of_key(&rt, "settings-views-builtin"), BUILTIN_NOTE);
    assert_eq!(text_of_key(&rt, "settings-view-4-summary"), "custom search");
    assert!(change_marks(&rt).is_empty());

    // A name that is taken is said while it is typed, and Add View adds nothing.
    click_shown(&mut rt, VIEW_NAME_INPUT_KEY);
    type_keys(&mut rt, "Mine");
    assert_eq!(
        text_of_key(&rt, "settings-view-draft-message"),
        "There is a view called Mine already."
    );
    // A query that cannot be read: the sentence, and the term it is about marked.
    rt.update(|s, _| {
        s.settings.view_name = rune::TextEdit::new("Security");
        s.settings.view_query = rune::TextEdit::new("org:acme milestone:q4");
        s.queue_view_draft_changed();
    });
    settle(&mut rt);
    assert_eq!(
        text_of_key(&rt, "settings-view-query-marked"),
        "org:acme milestone:q4"
    );
    assert!(
        text_of_key(&rt, VIEW_QUERY_CHECK_KEY)
            .contains("\"milestone:\" is not a filter GlintDiff knows."),
    );
    click_shown(&mut rt, "settings-view-submit");
    assert!(rt.state.settings.draft.review_queue.views.is_empty());
    assert!(text_of_key(&rt, "settings-views-notice").starts_with("✗ The query cannot be used:"));

    // A custom search says so as it is typed, and Add View adds it after the built-ins.
    click_shown(&mut rt, VIEW_QUERY_INPUT_KEY);
    rt.update(|s, _| {
        s.settings.view_query = rune::TextEdit::new("org:acme label:security");
        s.queue_view_draft_changed();
    });
    settle(&mut rt);
    assert_eq!(text_of_key(&rt, VIEW_QUERY_CHECK_KEY), CUSTOM_SEARCH_NOTE);
    click_shown(&mut rt, "settings-view-submit");
    assert_eq!(rt.state.settings.draft.review_queue.views.len(), 7);
    assert!(rt.state.settings.view_name.text.is_empty());

    // ↑ twice moves it above Snoozed and Mine; Remove on Mine removes it.
    click_shown(&mut rt, "settings-view-6-up");
    click_shown(&mut rt, "settings-view-5-up");
    click_shown(&mut rt, "settings-view-5-remove");
    assert_eq!(
        view_names(&rt),
        [
            "Needs review",
            "Re-review",
            "No open threads",
            "Has local drafts",
            "Security",
            "Snoozed"
        ]
    );
    assert!(change_marks(&rt).contains(&"settings-views-list-marked".to_string()));

    // Save writes the list, and the queue's tabs follow at once.
    rt.update(|s, _| {
        assert!(s.save_settings(true));
    });
    let text = std::fs::read_to_string(&cfg_path).unwrap();
    let block = format!(
        "[review_queue]\nenabled = false\nrefresh_after_minutes = 5\n\n{EDITED_VIEWS_TOML}"
    );
    assert!(text.contains(&block), "{text}");
    let tabs: Vec<&str> = rt
        .state
        .queue
        .views()
        .iter()
        .map(|(view, _)| view.name.as_str())
        .collect();
    assert_eq!(
        tabs,
        [
            "Needs review",
            "Re-review",
            "No open threads",
            "Has local drafts",
            "Security",
            "Snoozed"
        ]
    );
}

#[test]
fn settings_views_restore_the_builtins_and_reset_and_revert_the_list() {
    let fx = create_fixture();
    let mut config = glintdiff_core::config::AppConfig::default();
    config.review_queue.views = vec![QueueView {
        name: "Mine".to_string(),
        query: "author:@me".to_string(),
    }];
    let mut rt = window_runtime(app_without_cli_theme(&fx, config));
    rt.update(|s, _| {
        s.open_settings();
        s.settings.section = SettingsSection::QueueViews;
    });
    settle(&mut rt);
    assert!(rt.find("settings-views-builtin").is_none());
    click_shown(&mut rt, "settings-views-restore");
    assert!(rt.state.settings.draft.review_queue.views.is_empty());
    assert_eq!(
        text_of_key(&rt, "settings-views-notice"),
        "✓ Restored the built-in views."
    );
    assert!(rt.find("settings-views-restore").is_none());

    // Revert puts the saved list back; Reset Section the built-in views again.
    click_shown(&mut rt, "settings-views-list-revert");
    assert_eq!(view_names(&rt), ["Mine"]);
    rt.update(|s, _| s.reset_settings_section(SettingsSection::QueueViews, true));
    settle(&mut rt);
    assert!(rt.state.settings.draft.review_queue.views.is_empty());

    // Removing the view being edited clears the form with it.
    click_shown(&mut rt, "settings-view-0-edit");
    assert_eq!(rt.state.settings.view_name.text, "Needs review");
    rt.update(|s, _| s.remove_queue_view(0));
    assert!(rt.state.settings.view_name.text.is_empty());
    assert!(rt.state.settings.views.draft.editing.is_none());
    rt.update(|s, _| {
        s.revert_setting(
            glintdiff_core::settings_changes::SettingId::ReviewQueueViews,
            true,
        )
    });
    settle(&mut rt);

    // Removing the last view brings the built-in views back.
    rt.update(|s, _| {
        s.revert_setting(
            glintdiff_core::settings_changes::SettingId::ReviewQueueViews,
            true,
        )
    });
    settle(&mut rt);
    click_shown(&mut rt, "settings-view-0-remove");
    assert!(rt.state.settings.draft.review_queue.views.is_empty());
    assert_eq!(
        text_of_key(&rt, "settings-views-notice"),
        "✓ Removed view Mine. It was the last one, so the built-in views are back."
    );

    // Reset to Defaults resets the views too.
    rt.update(|s, _| {
        s.revert_setting(
            glintdiff_core::settings_changes::SettingId::ReviewQueueViews,
            true,
        )
    });
    rt.update(|s, _| s.reset_settings_to_defaults(true));
    assert!(rt.state.settings.draft.review_queue.views.is_empty());
}

/// The Review Queue page over Home, with the sample rows: Save as view and Edit views
/// are the page's.
fn page_with_rows(cfg_path: &Path) -> Runtime<AppState> {
    let mut state = AppState::from_config(create_fixture().config, false);
    state.settings.config_path_override = Some(cfg_path.to_path_buf());
    crate::home_scene(&mut state, QueueScene::Rows, 0, false);
    state.show_review_queue();
    runtime(state, true)
}

#[test]
fn save_as_view_keeps_the_view_with_the_filter_and_its_rows_are_the_ones_on_screen() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
    let mut rt = page_with_rows(&cfg_path);

    // Nothing to save without a filter.
    click(&mut rt, QUEUE_SAVE_VIEW_KEY);
    settle(&mut rt);
    assert_eq!(
        text_of_key(&rt, QUEUE_SAVE_VIEW_NOTICE_KEY),
        SAVE_FILTER_FIRST
    );
    assert!(rt.find(QUEUE_SAVE_VIEW_CARD_KEY).is_none());

    rt.update(|s, _| s.set_review_queue_filter("ci:passing"));
    settle(&mut rt);
    let shown: Vec<_> = rt
        .state
        .queue
        .rows()
        .iter()
        .map(|row| row.row.item.key.clone())
        .collect();
    assert!(!shown.is_empty());
    click(&mut rt, QUEUE_SAVE_VIEW_KEY);
    settle(&mut rt);
    assert!(rt.find(QUEUE_SAVE_VIEW_NOTICE_KEY).is_none());
    assert_eq!(
        text_of_key(&rt, "queue-save-view-query"),
        "review-requested:@me ci:passing"
    );

    // A name that is taken keeps the card open and says why.
    rt.update(|s, _| {
        s.queue.save_view_name = rune::TextEdit::new("Mine");
        s.save_view_name_changed();
    });
    settle(&mut rt);
    assert_eq!(
        text_of_key(&rt, "queue-save-view-problem"),
        "There is a view called Mine already."
    );
    click(&mut rt, "queue-save-view-save");
    settle(&mut rt);
    assert!(rt.find(QUEUE_SAVE_VIEW_CARD_KEY).is_some());
    assert!(rt.find(QUEUE_SAVE_VIEW_NAME_KEY).is_some());

    rt.update(|s, _| {
        s.queue.save_view_name = rune::TextEdit::new("Passing CI");
        s.save_view_name_changed();
    });
    click(&mut rt, "queue-save-view-save");
    settle(&mut rt);
    assert!(rt.find(QUEUE_SAVE_VIEW_CARD_KEY).is_none());
    assert!(rt.state.queue.filter.text.is_empty());
    let chosen = rt.state.queue.view_index();
    assert_eq!(rt.state.queue.views()[chosen].0.name, "Passing CI");
    let rows: Vec<_> = rt
        .state
        .queue
        .rows()
        .iter()
        .map(|row| row.row.item.key.clone())
        .collect();
    assert_eq!(rows, shown);
    let saved = glintdiff_core::config::AppConfig::load_from(&cfg_path).unwrap();
    assert_eq!(saved.review_queue.views.len(), 7);
    assert_eq!(
        saved.review_queue.views,
        rt.state.app_config.review_queue.views
    );
    assert!(saved.review_queue.enabled);
    assert!(
        rt.state
            .status_message
            .as_deref()
            .unwrap()
            .starts_with("Added view Passing CI. The built-in views are kept as your own.")
    );
}

/// The Review Queue page over Home with the scene's queue, in a window that takes keys,
/// with `providers` counting every time a host would be asked.
fn page_window_counting(cfg_path: &Path) -> (Runtime<AppState>, Arc<AtomicUsize>) {
    let mut state = AppState::from_config(create_fixture().config, false);
    state.settings.config_path_override = Some(cfg_path.to_path_buf());
    crate::home_scene(&mut state, QueueScene::Rows, 0, false);
    state.show_review_queue();
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&asked);
    let state = state.with_review_queue_providers(Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Vec::new()
    }));
    // Polled as the window is: a focus asked for by a press is given at the next frame.
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    settle(&mut rt);
    // The page reads the selected row's details on a thread that builds providers of its
    // own once; what is counted from here on is a host asked for a listing.
    asked.store(0, Ordering::SeqCst);
    (rt, asked)
}

fn shown_keys(rt: &Runtime<AppState>) -> Vec<glintdiff_core::review_queue::QueueItemKey> {
    rt.state
        .queue
        .rows()
        .iter()
        .map(|row| row.row.item.key.clone())
        .collect()
}

#[test]
fn a_custom_search_saved_with_its_filter_keeps_its_rows_without_asking_the_host() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
    let (mut rt, asked) = page_window_counting(&cfg_path);
    let runs = rt.state.queue.runs_started;

    // Mine, the built-in custom search, with a filter.
    rt.update(|s, _| s.select_review_queue_view(4));
    assert_eq!(rt.state.queue.views()[4].0.name, "Mine");
    rt.update(|s, _| s.set_review_queue_filter("-is:draft"));
    settle(&mut rt);
    let shown = shown_keys(&rt);
    assert!(!shown.is_empty());

    click(&mut rt, QUEUE_SAVE_VIEW_KEY);
    settle(&mut rt);
    rt.update(|s, _| {
        s.queue.save_view_name = rune::TextEdit::new("Mine, ready");
        s.save_view_name_changed();
    });
    click(&mut rt, "queue-save-view-save");
    settle(&mut rt);

    let chosen = rt.state.queue.view_index();
    assert_eq!(rt.state.queue.views()[chosen].0.name, "Mine, ready");
    assert_eq!(shown_keys(&rt), shown);
    assert_eq!(rt.state.queue.runs_started, runs);
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

#[test]
fn the_save_as_view_card_takes_the_typing_and_esc_cancels_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut rt, _) = page_window_counting(&dir.path().join("config.toml"));
    rt.update(|s, _| s.set_review_queue_filter("ci:passing"));
    settle(&mut rt);
    click(&mut rt, QUEUE_SAVE_VIEW_KEY);
    settle(&mut rt);
    assert!(field_has_focus(&rt, QUEUE_SAVE_VIEW_NAME_KEY));
    // Letters Home would take (o, r, f, x) are the name.
    type_keys(&mut rt, "for x");
    assert_eq!(rt.state.queue.save_view_name.text, "for x");
    assert!(rt.state.open_pr.input.text.is_empty());

    // One Esc cancels the card from its field, and the page stays.
    window_key(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(rt.find(QUEUE_SAVE_VIEW_CARD_KEY).is_none());
    assert!(rt.state.home.open);

    // Without the focus in the field, Esc still closes the card before anything else.
    click(&mut rt, QUEUE_SAVE_VIEW_KEY);
    settle(&mut rt);
    rt.update(|_, tx| tx.focus_when_shown(crate::home_ui::HOME_KEY, false));
    settle(&mut rt);
    window_key(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(rt.find(QUEUE_SAVE_VIEW_CARD_KEY).is_none());
    assert!(rt.state.home.open);
}

#[test]
fn removing_a_custom_search_view_in_settings_drops_its_listing_from_the_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let file = dir.path().join("review_queue.json");
    let mut state = AppState::from_config(create_fixture().config, false);
    state.settings.config_path_override = Some(cfg_path);
    crate::home_scene(&mut state, QueueScene::Rows, 0, false);
    let mut state = state.with_review_queue_snapshot(file.clone());
    state.queue.queue.save(&file).unwrap();
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("author:@me")
    );

    state.open_settings();
    let mut views = Vec::new();
    let mut form = glintdiff_core::review_queue::view_settings::ViewForm::default();
    assert!(form.remove(&mut views, 4));
    state.settings.draft.review_queue.views = views;
    assert!(state.save_settings(true));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("author:@me"), "{text}");
    assert_eq!(state.queue.views().len(), 5);
}

#[test]
fn edit_views_opens_settings_at_the_views() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = page_with_rows(&dir.path().join("config.toml"));
    click(&mut rt, QUEUE_EDIT_VIEWS_KEY);
    settle(&mut rt);
    assert!(rt.state.settings.open);
    assert_eq!(rt.state.settings.section, SettingsSection::QueueViews);
    assert!(rt.find("settings-views-list-rows").is_some());
    // The queue's switch leads the section; Edit views asks the window to scroll past it
    // to the views.
    assert!(rt.find("settings-toggle-review-queue").is_some());
    assert!(rt.find(crate::settings::views::VIEWS_NOTE_KEY).is_some());
    assert_eq!(
        rt.state.pending_scroll_key.as_deref(),
        Some(crate::settings::views::VIEWS_NOTE_KEY)
    );
}

#[test]
fn save_as_view_closes_on_tab_switch_and_respects_snooze_modal_esc_order() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
    let (mut rt, _) = page_window_counting(&cfg_path);

    // Clicking Save as view with empty filter shows a notice; editing filter clears it.
    click(&mut rt, QUEUE_SAVE_VIEW_KEY);
    settle(&mut rt);
    assert!(rt.state.queue.save_view_notice.is_some());
    rt.update(|s, _| s.set_review_queue_filter("ci:passing"));
    settle(&mut rt);
    assert!(rt.state.queue.save_view_notice.is_none());

    // Open Save as view on Needs review, then switch tab: card closes cleanly so another
    // tab's listing can never be copied under the original tab's query.
    click(&mut rt, QUEUE_SAVE_VIEW_KEY);
    settle(&mut rt);
    assert!(rt.state.queue.save_view.is_some());
    rt.update(|s, _| s.select_review_queue_view(4));
    settle(&mut rt);
    assert!(rt.state.queue.save_view.is_none());

    // With both Save as view card AND topmost snooze modal open, Esc dismisses the snooze
    // modal first while keeping Save as view open.
    rt.update(|s, _| s.select_review_queue_view(0));
    settle(&mut rt);
    click(&mut rt, QUEUE_SAVE_VIEW_KEY);
    settle(&mut rt);
    let first_key = rt.state.queue.rows()[0].row.item.key.clone();
    rt.update(|s, _| s.ask_snooze_review_queue_row(&first_key));
    rt.update(|_, tx| tx.focus_when_shown(crate::home_ui::HOME_KEY, false));
    settle(&mut rt);
    assert!(rt.state.queue.snooze.is_some());
    assert!(rt.state.queue.save_view.is_some());

    window_key(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(
        rt.state.queue.snooze.is_none(),
        "Esc must close topmost snooze modal first"
    );
    assert!(
        rt.state.queue.save_view.is_some(),
        "save_view stays open behind it"
    );

    window_key(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(rt.state.queue.save_view.is_none());

    // Closing the Home overlay clears any open save_view card and notice.
    click(&mut rt, QUEUE_SAVE_VIEW_KEY);
    settle(&mut rt);
    assert!(rt.state.queue.save_view.is_some());
    rt.update(|s, _| {
        s.home.open = true;
        s.close_home();
    });
    assert!(rt.state.queue.save_view.is_none());
    assert!(rt.state.queue.save_view_notice.is_none());
}

#[test]
fn save_as_view_copies_listing_before_retain_views_when_source_view_removed_externally() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
    let (mut rt, asked) = page_window_counting(&cfg_path);
    let runs = rt.state.queue.runs_started;

    // Open Save as view on Mine (custom search) with a filter.
    rt.update(|s, _| s.select_review_queue_view(4));
    assert_eq!(rt.state.queue.views()[4].0.name, "Mine");
    rt.update(|s, _| s.set_review_queue_filter("-is:draft"));
    settle(&mut rt);
    let shown = shown_keys(&rt);
    assert!(!shown.is_empty());

    click(&mut rt, QUEUE_SAVE_VIEW_KEY);
    settle(&mut rt);
    // Externally remove Mine from config.toml before submitting Save as view.
    let mut ext = glintdiff_core::config::AppConfig::default();
    ext.review_queue.enabled = true;
    ext.review_queue.views = glintdiff_core::review_queue::builtin_views()
        .into_iter()
        .filter(|v| v.name != "Mine")
        .collect();
    glintdiff_core::config_paths::ConfigPaths::for_file(&cfg_path)
        .save(&ext)
        .unwrap();

    rt.update(|s, _| {
        s.queue.save_view_name = rune::TextEdit::new("Mine, ready");
        s.save_view_name_changed();
    });
    click(&mut rt, "queue-save-view-save");
    settle(&mut rt);

    assert_eq!(shown_keys(&rt), shown);
    assert_eq!(rt.state.queue.runs_started, runs);
    assert_eq!(asked.load(Ordering::SeqCst), 0);
}

#[test]
fn settings_choose_the_view_home_opens_on_and_follow_a_renamed_view() {
    use crate::settings::views::HOME_VIEW_LABEL_KEY;

    let fx = create_fixture();
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    // The two keys Home had before are still in the file.
    std::fs::write(
        &cfg_path,
        "[review_queue]\nenabled = true\nhome_suggestions = false\nhome_filter = \"ci:passing\"\n",
    )
    .unwrap();
    let config = glintdiff_core::config::AppConfig::load_from(&cfg_path).unwrap();
    assert!(glintdiff_core::config::review_queue_startup_warnings(&config).is_empty());
    let mut state = app_without_cli_theme(&fx, config);
    assert_eq!(state.status_message, None);
    state.settings.config_path_override = Some(cfg_path.clone());
    let mut rt = window_runtime(state);
    rt.update(|s, _| {
        s.open_settings();
        s.settings.section = SettingsSection::QueueViews;
    });
    settle(&mut rt);
    let drawn = drawn_text(&rt);
    assert!(!drawn.contains("Suggested reviews"), "{drawn}");

    // The first view, then each view by name, and round again.
    assert_eq!(
        text_of_key(&rt, HOME_VIEW_LABEL_KEY),
        "First view (Needs review)"
    );
    click_shown(&mut rt, "settings-home-view-next");
    assert_eq!(
        rt.state.settings.draft.review_queue.home_view,
        "Needs review"
    );
    click_shown(&mut rt, "settings-home-view-next");
    assert_eq!(text_of_key(&rt, HOME_VIEW_LABEL_KEY), "Re-review");
    click_shown(&mut rt, "settings-home-view-prev");
    click_shown(&mut rt, "settings-home-view-prev");
    assert_eq!(rt.state.settings.draft.review_queue.home_view, "");
    click_shown(&mut rt, "settings-home-view-prev");
    assert_eq!(rt.state.settings.draft.review_queue.home_view, "Snoozed");
    click_shown(&mut rt, "settings-home-view-prev");
    assert_eq!(rt.state.settings.draft.review_queue.home_view, "Mine");

    // Renaming the view takes the setting along; removing it lets go of it.
    let mine = glintdiff_core::review_queue::view_settings::rows(
        &rt.state.settings.draft.review_queue.views,
    )
    .iter()
    .position(|row| row.name == "Mine")
    .unwrap();
    rt.update(|s, _| {
        s.edit_queue_view(mine);
        s.settings.view_name = rune::TextEdit::new("My changes");
        s.submit_queue_view();
    });
    assert_eq!(rt.state.settings.draft.review_queue.home_view, "My changes");
    rt.update(|s, _| s.remove_queue_view(mine));
    assert_eq!(rt.state.settings.draft.review_queue.home_view, "");

    // Saved, the view is in the file, and so are the old keys as they were written.
    rt.update(|s, _| {
        s.step_home_view(false);
        assert!(s.save_settings(true));
    });
    let text = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(text.contains("home_view = \"Snoozed\""), "{text}");
    assert!(text.contains("home_suggestions = false"), "{text}");
    assert!(text.contains("home_filter = \"ci:passing\""), "{text}");
    // Home opens on it now.
    rt.update(|s, _| {
        s.settings.open = false;
        s.toggle_home();
    });
    let at = rt.state.queue.view_index();
    assert_eq!(rt.state.queue.views()[at].0.name, "Snoozed");
}
