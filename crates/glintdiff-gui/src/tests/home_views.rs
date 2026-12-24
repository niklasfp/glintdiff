//! The views of the Review Queue: saved from Home with a filter, and edited in Settings.

use super::*;
use crate::review_queue_ui::{
    QUEUE_EDIT_VIEWS_KEY, QUEUE_FILTER_ERROR_KEY, QUEUE_FILTER_KEY, QUEUE_SAVE_VIEW_CARD_KEY,
    QUEUE_SAVE_VIEW_KEY, QUEUE_SAVE_VIEW_NAME_KEY, QueueScene,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::settings::SettingsSection;
use glintdiff_core::config_paths::ConfigPaths;
use glintdiff_core::review_queue::view_settings::SAVE_FILTER_FIRST;

/// Home on the Review Queue, with the sample rows: Save as view and Edit views
/// are the page's.
fn page_with_rows(cfg_path: &Path) -> Runtime<AppState> {
    let mut state = AppState::from_config(create_fixture().config, false);
    state.config_paths = ConfigPaths::for_file(cfg_path);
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
    assert!(rt.find(QUEUE_SAVE_VIEW_KEY).is_none());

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

#[test]
fn save_as_view_is_there_with_a_filter_that_can_be_used_and_leaves_the_field_alone() {
    for size in [13.0, 20.0] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = glintdiff_core::config::AppConfig::default();
        config.ui.fonts.interface.size = size;
        let (mut rt, _) = page_window_counting(&dir.path().join("config.toml"));
        rt.update(|s, _| s.app_config.ui.fonts = config.ui.fonts.clone());
        // Until the button beside the field has the size the font gives it.
        settle(&mut rt);
        settle(&mut rt);

        // An empty line is only the field, and the key says what it needs.
        let empty = rect_of_key(&rt, QUEUE_FILTER_KEY);
        assert!(rt.find(QUEUE_SAVE_VIEW_KEY).is_none());
        window_key(&mut rt, Key::Text("S".into()), plain());
        assert_eq!(rt.state.status_message.as_deref(), Some(SAVE_FILTER_FIRST));
        assert!(rt.state.queue.save_view.is_none());

        // What cannot be read has a sentence of its own, which says nothing about saving.
        rt.update(|s, _| s.set_review_queue_filter("ci:no"));
        settle(&mut rt);
        assert!(rt.find(QUEUE_SAVE_VIEW_KEY).is_none());
        let sentence = text_of_key(&rt, QUEUE_FILTER_ERROR_KEY);
        assert!(!sentence.to_lowercase().contains("save"), "{sentence}");
        rt.update(|s, _| s.status_message = None);
        window_key(&mut rt, Key::Text("S".into()), plain());
        assert_eq!(rt.state.status_message.as_deref(), Some(SAVE_FILTER_FIRST));
        assert_eq!(rect_of_key(&rt, QUEUE_FILTER_KEY), empty);

        rt.update(|s, _| s.set_review_queue_filter("ci:passing"));
        settle(&mut rt);
        let field = rect_of_key(&rt, QUEUE_FILTER_KEY);
        assert_eq!(field, empty, "the field moved when the button came");
        let button = rect_of_key(&rt, QUEUE_SAVE_VIEW_KEY);
        assert_eq!((button[1], button[3]), (field[1], field[3]));
        assert_eq!(
            help_of_key(&rt, QUEUE_SAVE_VIEW_KEY).as_deref(),
            Some("Keep this filter as a view in the list on the left (S)")
        );
    }
}

/// Home on the Review Queue with the scene's queue, in a window that takes keys,
/// with `providers` counting every time a host would be asked.
pub(super) fn page_window_counting(cfg_path: &Path) -> (Runtime<AppState>, Arc<AtomicUsize>) {
    let mut state = AppState::from_config(create_fixture().config, false);
    state.config_paths = ConfigPaths::for_file(cfg_path);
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
    std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
    state.config_paths = ConfigPaths::for_file(&cfg_path);
    crate::home_scene(&mut state, QueueScene::Rows, 0, false);
    let mut state = state.with_review_queue_snapshot(file.clone());
    state.queue.queue.save(&file).unwrap();
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("author:@me")
    );

    state.open_settings();
    state.remove_queue_view(4);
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
        rt.state.settings.scroll_to.as_deref(),
        Some(crate::settings::views::VIEWS_NOTE_KEY)
    );
}

#[test]
fn save_as_view_closes_on_tab_switch_and_respects_snooze_modal_esc_order() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
    let (mut rt, _) = page_window_counting(&cfg_path);

    rt.update(|s, _| s.set_review_queue_filter("ci:passing"));
    settle(&mut rt);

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

    // Closing the Home overlay clears any open save_view card.
    click(&mut rt, QUEUE_SAVE_VIEW_KEY);
    settle(&mut rt);
    assert!(rt.state.queue.save_view.is_some());
    rt.update(|s, _| {
        s.home.open = true;
        s.close_home();
    });
    assert!(rt.state.queue.save_view.is_none());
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
