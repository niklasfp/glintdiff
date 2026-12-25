//! What the reader does after they asked for something: they type, open a dialog, close an item or
//! filter the commits. None of it is lost when what they asked for arrives.

use super::*;
use crate::history_ui::COMMIT_FILTER_KEY;
use crate::home_ui::HomePlace;
use crate::review_queue_ui::{QUEUE_FILTER_KEY, QUEUE_SAVE_VIEW_NAME_KEY};
use crate::settings::SettingsSection;

/// `Esc` closes the palette and `field` below it has the keyboard, with what is typed next.
fn palette_gives_back(rt: &mut Runtime<AppState>, field: &'static str, when: &str) {
    assert!(rt.state.palette_open, "{when}");
    press(rt, Key::Escape, plain());
    settle(rt);
    assert!(!rt.state.palette_open, "{when}");
    assert!(field_has_focus(rt, field), "{field} {when}");
    let tab = rt.state.tab();
    text_key(rt, "4");
    assert_eq!(rt.state.tab(), tab, "typed, not a tab key, {when}");
}

#[test]
fn a_field_under_a_dialog_has_the_keyboard_again_when_the_dialog_closes() {
    let (_fx, mut rt, _, _) = two_items();
    // Nothing arrives, or the commit that was asked for before.
    for arrives in [false, true] {
        let when = format!("a commit arrives: {arrives}");
        if arrives {
            let newest = listed_commits(&rt.state)[0].clone();
            rt.update(|s, _| s.press_commit(&newest));
        }
        type_into(&mut rt, COMMIT_FILTER_KEY);
        text_key(&mut rt, "a");
        press(&mut rt, Key::Text("k".into()), command());
        deliver(&mut rt);
        palette_gives_back(&mut rt, COMMIT_FILTER_KEY, &when);
        assert_eq!(rt.state.focused_pane(), FocusPane::Files, "{when}");
        rt.update(|s, tx| {
            s.history.filter.clear();
            s.focus_pane(FocusPane::Diff, tx);
        });
        rest(&mut rt);
    }
}

#[test]
fn the_question_box_under_a_dialog_has_the_keyboard_again_after_a_review_arrived() {
    let (_fx, mut rt, items) = three_items();
    for number in ["1", "3"] {
        item_key(&mut rt, number);
        deliver(&mut rt);
        text_key(&mut rt, "2");
        rt.update(|s, _| s.show_inspector_tab(InspectorTab::Assistant));
        deliver(&mut rt);
    }
    item_key(&mut rt, "1");
    type_into(&mut rt, crate::ASSISTANT_INPUT_KEY);
    press(&mut rt, Key::Text("k".into()), command());
    deliver(&mut rt);
    assert_eq!(active(&rt.state).id, items[0].id);
    palette_gives_back(
        &mut rt,
        crate::ASSISTANT_INPUT_KEY,
        "after the review arrived",
    );
    assert_eq!(rt.state.assistant_input.text, "4");
}

#[test]
fn a_field_that_is_gone_when_the_dialog_over_it_closes_gives_the_keyboard_to_the_pane() {
    let (_fx, mut rt, _, _) = two_items();
    item_key(&mut rt, "2");
    deliver(&mut rt);
    text_key(&mut rt, "1");
    deliver(&mut rt);
    item_key(&mut rt, "1");
    deliver(&mut rt);
    type_into(&mut rt, COMMIT_FILTER_KEY);
    press(&mut rt, Key::Text("k".into()), command());
    rt.update(|s, _| s.switch_to_item_at(2));
    press(&mut rt, Key::Escape, plain());
    deliver(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Overview);
    keyboard_is_in_its_pane(&rt, "after the field is gone");
}

// ----- What was opened while a repository opens ----------------------------------------------

#[test]
fn a_repository_that_arrives_leaves_the_dialog_that_was_opened_since() {
    let (_fx, mut rt, _, _) = two_items();
    text_key(&mut rt, "2");
    deliver(&mut rt);
    for (chord, typed) in [
        (
            "k",
            (|s| s.palette_query.text.clone()) as fn(&AppState) -> String,
        ),
        ("l", |s| s.open_pr.input.text.clone()),
    ] {
        item_key(&mut rt, "2");
        press(&mut rt, Key::Text(chord.into()), command());
        assert!(rt.state.dialog_open(), "⌘{chord}");
        text_key(&mut rt, "a");
        while answer(&mut rt) {
            assert!(rt.state.dialog_open(), "⌘{chord} is still there");
        }
        text_key(&mut rt, "4");
        assert_eq!(typed(&rt.state), "a4", "⌘{chord}");
        press(&mut rt, Key::Escape, plain());
        deliver(&mut rt);
        assert!(!rt.state.dialog_open(), "⌘{chord}");
        assert_eq!(active(&rt.state).title.name, "feat/linked", "⌘{chord}");
        keyboard_is_in_its_pane(&rt, &format!("after ⌘{chord}"));
        item_key(&mut rt, "1");
        deliver(&mut rt);
    }
}

#[test]
fn a_dialog_a_repository_was_asked_for_in_does_not_hold_it_back() {
    let (_fx, mut rt, _, _) = two_items();
    rt.update(|s, _| s.open_about_modal());
    rest(&mut rt);
    assert!(rt.state.dialog_open());
    rt.update(|s, _| s.switch_to_item_at(2));
    deliver(&mut rt);
    assert_eq!(active(&rt.state).title.name, "feat/linked");
}

#[test]
fn closing_the_item_on_its_way_in_the_switcher_closes_the_switcher() {
    let (_fx, mut rt, items) = three_items();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    let (first, second) = (items[0].id, items[1].id);
    rt.update(move |s, _| s.close_item(first));
    press(&mut rt, Key::Text("l".into()), command());
    // What shows now is the third one, and it does not take the switcher away later.
    click(&mut rt, &format!("switcher-close-{second}"));
    rest(&mut rt);
    assert!(!rt.state.open_pr.open);
    deliver(&mut rt);
    assert_eq!(active(&rt.state).id, items[2].id);
    assert_eq!(ids(&rt), [items[2].id]);
    keyboard_is_in_its_pane(&rt, "after the switcher");
}

#[test]
fn a_repository_that_arrives_under_home_leaves_it_as_it_is() {
    let (_fx, mut rt, _) = three_items();
    for place in [HomePlace::Queue, HomePlace::Repositories] {
        item_key(&mut rt, "1");
        deliver(&mut rt);
        item_key(&mut rt, "2");
        text_key(&mut rt, "Q");
        rt.update(move |s, _| s.show_home_place(place));
        rest(&mut rt);
        text_key(&mut rt, "j");
        let before = at_home(&rt.state);
        let cursor = rt.state.home.cursor;
        assert!(rt.state.is_opening_repository());
        while answer(&mut rt) {
            assert!(rt.state.home.open, "{place:?}");
            assert_eq!(at_home(&rt.state), before, "{place:?}");
            assert_eq!(rt.state.home.cursor, cursor, "{place:?}");
            assert_eq!(focused_key(&rt).as_deref(), Some(HOME_KEY), "{place:?}");
        }
        assert_eq!(active(&rt.state).title.name, "feat/linked");
        press(&mut rt, Key::Escape, plain());
        rest(&mut rt);
        assert!(!rt.state.home.open);
        keyboard_is_in_its_pane(&rt, "after Home");
    }
}

#[test]
fn a_repository_that_arrives_under_home_leaves_the_filter_line_as_it_is() {
    let (_fx, mut rt, _) = three_items();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    item_key(&mut rt, "2");
    text_key(&mut rt, "Q");
    type_into(&mut rt, QUEUE_FILTER_KEY);
    text_key(&mut rt, "a");
    while answer(&mut rt) {
        assert!(rt.state.home.open);
        assert!(field_has_focus(&rt, QUEUE_FILTER_KEY));
    }
    text_key(&mut rt, "4");
    assert_eq!(rt.state.queue.filter.text, "a4");
    assert_eq!(active(&rt.state).title.name, "feat/linked");
}

/// Settings with what a reader leaves half done there: a connection that is not filled in, a
/// change that could not be saved, and text in a field that has the keyboard.
fn begin_in_settings(rt: &mut Runtime<AppState>) {
    use glintdiff_core::provider_setup::{ProviderKind, SetupField};
    use glintdiff_core::settings_changes::SettingId;
    press(rt, Key::Text(",".into()), command());
    rt.update(|s, _| {
        s.change_setting(SettingId::OverviewRail, |c| {
            c.diff.overview_rail = !c.diff.overview_rail;
        });
        s.show_settings_section(SettingsSection::Providers);
        let method = SettingId::Provider(ProviderKind::GitHub, SetupField::Method);
        s.change_provider(ProviderKind::GitHub, method, |form| {
            form.set_method_index(1);
        });
    });
    rest(rt);
    type_into(rt, SERVER_FIELD);
    text_key(rt, "a");
}

const SERVER_FIELD: &str = "settings-github-mcp-server-input";

fn half_done(rt: &Runtime<AppState>, typed: &str, when: &str) {
    use glintdiff_core::provider_setup::{ProviderKind, SetupField};
    use glintdiff_core::settings_changes::SettingId;
    let s = &rt.state;
    assert!(s.settings.open, "{when}");
    assert_eq!(s.settings.section, SettingsSection::Providers, "{when}");
    assert!(!s.settings.unfinished(&s.app_config).is_empty(), "{when}");
    assert!(!s.settings.failed.is_empty(), "not saved, {when}");
    assert!(field_has_focus(rt, SERVER_FIELD), "{when}");
    let server = SettingId::Provider(ProviderKind::GitHub, SetupField::McpServer);
    assert_eq!(s.settings.texts[&server].edit.text, typed, "{when}");
}

#[test]
fn what_arrives_under_settings_leaves_them_as_they_are() {
    // Another repository, and another review of the one that is open.
    for (from, to) in [("1", "2"), ("1", "3")] {
        let (_fx, mut rt, items) = three_items();
        item_key(&mut rt, from);
        deliver(&mut rt);
        item_key(&mut rt, to);
        begin_in_settings(&mut rt);
        half_done(&rt, "a", to);
        while answer(&mut rt) {
            half_done(&rt, "a", to);
        }
        text_key(&mut rt, "4");
        half_done(&rt, "a4", to);
        let at = to.parse::<usize>().unwrap() - 1;
        assert_eq!(active(&rt.state).id, items[at].id);
        // Out of the field, and out of Settings: the review that arrived is under them.
        press(&mut rt, Key::Escape, plain());
        press(&mut rt, Key::Escape, plain());
        deliver(&mut rt);
        assert!(!rt.state.covers_review(), "{to}");
        assert_eq!(rt.state.tab(), items[at].tab);
        keyboard_is_in_its_pane(&rt, "after Settings");
    }
}

#[test]
fn what_arrives_under_settings_over_home_closes_the_home_it_was_asked_for_from() {
    for home_since in [false, true] {
        let when = format!("Home was opened since: {home_since}");
        let (_fx, mut rt, items) = three_items();
        item_key(&mut rt, "1");
        deliver(&mut rt);
        if home_since {
            item_key(&mut rt, "2");
            text_key(&mut rt, "Q");
        } else {
            text_key(&mut rt, "Q");
            item_key(&mut rt, "2");
        }
        begin_in_settings(&mut rt);
        while answer(&mut rt) {
            half_done(&rt, "a", &when);
        }
        assert_eq!(active(&rt.state).id, items[1].id, "{when}");
        press(&mut rt, Key::Escape, plain());
        press(&mut rt, Key::Escape, plain());
        deliver(&mut rt);
        assert!(!rt.state.settings.open, "{when}");
        assert_eq!(rt.state.home.open, home_since, "{when}");
        if home_since {
            assert_eq!(focused_key(&rt).as_deref(), Some(HOME_KEY), "{when}");
            press(&mut rt, Key::Escape, plain());
            settle(&mut rt);
        }
        keyboard_is_in_its_pane(&rt, &when);
    }
}

#[test]
fn settings_that_were_open_give_way_to_what_is_asked_for() {
    let (_fx, mut rt, items) = three_items();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    for (key, at_once) in [("2", false), ("1", false), ("3", true), ("3", true)] {
        press(&mut rt, Key::Text(",".into()), command());
        assert!(rt.state.settings.open);
        item_key(&mut rt, key);
        assert_eq!(rt.state.settings.open, !at_once, "⌘{key}");
        deliver(&mut rt);
        assert!(!rt.state.covers_review(), "⌘{key}");
        let at = key.parse::<usize>().unwrap() - 1;
        assert_eq!(active(&rt.state).id, items[at].id);
        keyboard_is_in_its_pane(&rt, &format!("⌘{key} from Settings"));
    }
}

/// A half-typed address of an MCP server that has a login stays in its field, whatever arrives.
#[test]
fn what_arrives_applies_no_server_that_would_remove_a_login() {
    use crate::tests::settings::SettingsFile;
    use glintdiff_core::config_paths::ConfigPaths;
    use glintdiff_core::provider_setup::{ProviderKind, SetupField};
    use glintdiff_core::settings_changes::SettingId;
    let text = "[github]\nbackend = \"mcp\"\n\n[mcp_servers.github]\n\
                transport = \"streamable_http\"\nurl = \"https://one.example.com/mcp\"\n\
                bearer_token_env = \"ONE_TOKEN\"\n";
    // Settings was open before, and it was opened since.
    for since in [false, true] {
        let file = SettingsFile::new(text);
        let (fx, linked) = open_work_fixture();
        let config = GuiConfig {
            cli_theme: None,
            ..fx.config.clone()
        };
        let paths = ConfigPaths::for_file(&file.path);
        let mut rt = polled_window(AppState::from_config_at(config, &paths, false));
        settle(&mut rt);
        rt.update(|s, _| s.open_worktree_repository(linked));
        settle(&mut rt);
        rt.update(|s, _| s.hold_answers());
        if since {
            item_key(&mut rt, "1");
        }
        press(&mut rt, Key::Text(",".into()), command());
        rt.update(|s, _| s.show_settings_section(SettingsSection::Providers));
        rest(&mut rt);
        if !since {
            item_key(&mut rt, "1");
        }
        let before = active(&rt.state).id;
        type_into(&mut rt, SERVER_FIELD);
        press(&mut rt, Key::Command('a'), command());
        text_key(&mut rt, "https://tw");
        deliver(&mut rt);
        assert_ne!(active(&rt.state).id, before, "it arrived");
        assert_eq!(rt.state.settings.open, since);
        rt.update(|s, _| s.open_settings_at(SettingsSection::Providers));
        deliver(&mut rt);
        assert_eq!(file.text(), text);
        assert_eq!(rt.state.app_config, file.config());
        let server = SettingId::Provider(ProviderKind::GitHub, SetupField::McpServer);
        let typed = &rt.state.settings.texts[&server].edit.text;
        assert_eq!(typed, "https://tw", "opened since: {since}");
        assert!(rt.find("settings-github-mcp-server-change").is_some());
    }
}

#[test]
fn a_repository_waits_for_the_pattern_that_is_typed_in_settings() {
    let (_fx, mut rt, items) = three_items();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    item_key(&mut rt, "2");
    press(&mut rt, Key::Text(",".into()), command());
    rt.update(|s, _| {
        s.show_settings_section(SettingsSection::Patterns);
        s.add_pattern(glintdiff_core::autolink_settings::PatternScope::Repository);
    });
    rest(&mut rt);
    let prefix = crate::settings::patterns::PATTERN_PREFIX_INPUT_KEY;
    type_into(&mut rt, prefix);
    deliver(&mut rt);
    text_key(&mut rt, "Q");
    assert_eq!(rt.state.patterns_ui.prefix.text, "Q", "text, not a command");
    assert_eq!(active(&rt.state).id, items[0].id, "it waits");
    assert!(!rt.state.switch_awaits_answer());
    rt.update(|s, _| s.close_pattern_card());
    deliver(&mut rt);
    assert_eq!(active(&rt.state).id, items[1].id);
    assert!(rt.state.settings.open, "Settings was opened since");
}

/// Opens the question how long to snooze the chosen row, or the card that asks for the name of
/// a view, and says whether it is open.
type HomeQuestion = (fn(&mut Runtime<AppState>), fn(&AppState) -> bool);

const HOME_QUESTIONS: [HomeQuestion; 2] = [
    (|rt| text_key(rt, "z"), |s| s.queue.snooze.is_some()),
    (
        |rt| {
            rt.update(|s, _| {
                s.set_review_queue_filter("ci:failing");
                s.begin_save_queue_view();
            });
            rest(rt);
            type_into(rt, QUEUE_SAVE_VIEW_NAME_KEY);
            text_key(rt, "4");
        },
        |s| s.queue.save_view.is_some() && s.queue.save_view_name.text == "4",
    ),
];

#[test]
fn a_repository_that_arrives_under_home_leaves_its_questions_open() {
    for (ask, asks) in HOME_QUESTIONS {
        let (_fx, mut rt, items) = three_items();
        item_key(&mut rt, "1");
        deliver(&mut rt);
        item_key(&mut rt, "2");
        text_key(&mut rt, "Q");
        ask(&mut rt);
        assert!(asks(&rt.state));
        while answer(&mut rt) {
            assert!(rt.state.home.open && asks(&rt.state));
        }
        press(&mut rt, Key::Escape, plain());
        rest(&mut rt);
        assert!(!asks(&rt.state) && rt.state.home.open);
        deliver(&mut rt);
        assert!(rt.state.home.open, "Home was opened since");
        assert_eq!(active(&rt.state).id, items[1].id);
    }
}

#[test]
fn a_repository_asked_for_from_home_waits_for_a_question_opened_since() {
    for (ask, asks) in HOME_QUESTIONS {
        let (_fx, mut rt, items) = three_items();
        item_key(&mut rt, "1");
        deliver(&mut rt);
        text_key(&mut rt, "Q");
        item_key(&mut rt, "2");
        ask(&mut rt);
        assert!(asks(&rt.state));
        deliver(&mut rt);
        assert_eq!(active(&rt.state).id, items[0].id, "it waits");
        assert!(rt.state.home.open && asks(&rt.state));
        press(&mut rt, Key::Escape, plain());
        rest(&mut rt);
        assert!(!asks(&rt.state));
        deliver(&mut rt);
        assert_eq!(active(&rt.state).id, items[1].id);
        assert!(!rt.state.home.open, "it was asked for from Home");
        keyboard_is_in_its_pane(&rt, "after the question");
    }
}

// ----- Closing an item while one is opening ---------------------------------------------------

fn ids(rt: &Runtime<AppState>) -> Vec<u64> {
    let items = rt.state.open_items.items();
    items.iter().map(|item| item.id).collect()
}

#[test]
fn an_item_that_was_closed_goes_away_when_the_one_beside_it_is_asked_for_again() {
    // The second item is another working tree. The third one is another review of the first.
    for closed in [0, 2] {
        let (_fx, mut rt, items) = three_items();
        item_key(&mut rt, &(closed + 1).to_string());
        deliver(&mut rt);
        let id = items[closed].id;
        rt.update(move |s, _| s.close_item(id));
        item_key(&mut rt, "2");
        deliver(&mut rt);
        assert_eq!(active(&rt.state).id, items[1].id);
        assert!(!ids(&rt).contains(&id), "item {closed} is closed");
        assert_eq!(ids(&rt).len(), 2);
    }
}

#[test]
fn an_item_that_was_closed_stays_when_another_one_than_the_one_beside_it_is_asked_for() {
    let (_fx, mut rt, items) = three_items();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    let id = items[0].id;
    rt.update(move |s, _| s.close_item(id));
    item_key(&mut rt, "3");
    deliver(&mut rt);
    assert_eq!(active(&rt.state).id, items[2].id);
    assert_eq!(ids(&rt).len(), 3, "its close was called off");
}

#[test]
fn an_item_that_is_closed_while_it_opens_does_not_come() {
    // Another working tree, and another review of the one on screen.
    for (from, to) in [(0, 1), (0, 2), (2, 0)] {
        for answers in 0..3 {
            let when = format!("{from} to {to} after {answers} answers");
            let (_fx, mut rt, items) = three_items();
            item_key(&mut rt, &(from + 1).to_string());
            deliver(&mut rt);
            text_key(&mut rt, "2");
            deliver(&mut rt);
            let before = kept(&rt.state);
            item_key(&mut rt, &(to + 1).to_string());
            for _ in 0..answers {
                if active(&rt.state).id == items[from].id {
                    answer(&mut rt);
                }
            }
            let there = active(&rt.state).id == items[to].id;
            let id = items[to].id;
            rt.update(move |s, _| s.close_item(id));
            deliver(&mut rt);
            assert!(!ids(&rt).contains(&id), "{when}");
            assert_eq!(ids(&rt).len(), 2, "{when}");
            if !there {
                assert_eq!(active(&rt.state).id, items[from].id, "{when}");
                assert_eq!(rt.state.tab(), WindowTab::Changes, "{when}");
                assert!(before.is(&kept(&rt.state)), "{when}");
                assert_eq!(pane::fault_in_pane(&rt.state), None, "{when}");
            }
            assert!(rt.state.on_its_way.is_none(), "{when}");
            keyboard_is_in_its_pane(&rt, &when);
        }
    }
}

#[test]
fn the_item_on_its_way_takes_the_place_of_the_one_that_is_closed_meanwhile() {
    let (_fx, mut rt, items) = three_items();
    item_key(&mut rt, "2");
    deliver(&mut rt);
    let (first, second) = (items[0].id, items[1].id);
    item_key(&mut rt, "1");
    rt.update(move |s, _| s.close_item(second));
    deliver(&mut rt);
    assert_eq!(active(&rt.state).id, first, "not the one beside it");
    assert_eq!(ids(&rt), [first, items[2].id]);
}

/// Closes `item` as the strip does, or with its button in the switcher.
fn close(rt: &mut Runtime<AppState>, item: u64, in_switcher: bool) {
    if in_switcher {
        press(rt, Key::Text("l".into()), command());
        click(rt, &format!("switcher-close-{item}"));
    } else {
        rt.update(move |s, _| s.close_item(item));
    }
    rest(rt);
}

#[test]
fn an_item_that_was_asked_for_again_is_closed_as_any_other() {
    // Left for another working tree, or another review of its own, and asked for again before
    // that one is there.
    for (in_switcher, answers) in [(false, 0), (false, 1), (true, 0)] {
        for (shown, other) in [(0, 1), (0, 2), (2, 0), (1, 2)] {
            let when = format!("{shown} by way of {other}, {answers}, {in_switcher}");
            let (_fx, mut rt, items) = three_items();
            item_key(&mut rt, &(shown + 1).to_string());
            deliver(&mut rt);
            item_key(&mut rt, &(other + 1).to_string());
            item_key(&mut rt, &(shown + 1).to_string());
            for _ in 0..answers {
                answer(&mut rt);
            }
            let id = items[shown].id;
            assert_eq!(active(&rt.state).id, id, "{when}");
            close(&mut rt, id, in_switcher);
            deliver(&mut rt);
            let beside = items[if shown == 2 { 1 } else { shown + 1 }].id;
            assert_eq!(active(&rt.state).id, beside, "{when}");
            assert!(!ids(&rt).contains(&id), "{when}");
            assert_eq!(ids(&rt).len(), 2, "{when}");
            assert!(rt.state.on_its_way.is_none(), "{when}");
            keyboard_is_in_its_pane(&rt, &when);
        }
    }
}

#[test]
fn the_last_item_that_was_asked_for_again_closes_the_repository() {
    for in_switcher in [false, true] {
        let (_fx, mut rt, _, _) = two_items();
        let all = ids(&rt);
        item_key(&mut rt, "2");
        item_key(&mut rt, "1");
        close(&mut rt, all[1], in_switcher);
        press(&mut rt, Key::Escape, plain());
        close(&mut rt, all[0], in_switcher);
        deliver(&mut rt);
        assert!(ids(&rt).is_empty(), "{in_switcher}");
        assert!(rt.state.workspace.is_none(), "{in_switcher}");
    }
}

#[test]
fn an_item_that_is_asked_for_while_a_pull_request_is_fetched_can_be_closed() {
    let (_fx, mut rt, items) = three_items();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    let (first, second) = (items[0].id, items[1].id);
    rt.update(move |s, _| {
        s.open_pr.fetching = Some("#7".into());
        s.switch_to_item(first);
        s.close_item(first);
    });
    deliver(&mut rt);
    assert_eq!(active(&rt.state).id, second);
    assert_eq!(ids(&rt), [second, items[2].id]);
}

#[test]
fn both_items_go_when_the_one_beside_a_closed_one_is_closed_before_it_is_there() {
    let (_fx, mut rt, items) = three_items();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    let (first, second) = (items[0].id, items[1].id);
    rt.update(move |s, _| s.close_item(first));
    rt.update(move |s, _| s.close_item(second));
    deliver(&mut rt);
    assert_eq!(ids(&rt), [items[2].id]);
    assert_eq!(active(&rt.state).id, items[2].id);
}

#[test]
fn the_last_two_items_closed_one_after_the_other_leave_home() {
    let (_fx, mut rt, _, _) = two_items();
    let all = ids(&rt);
    let (first, second) = (all[0], all[1]);
    rt.update(move |s, _| s.close_item(first));
    rt.update(move |s, _| s.close_item(second));
    deliver(&mut rt);
    assert!(ids(&rt).is_empty());
    assert!(rt.state.workspace.is_none());
}

// ----- A file opened before it is known that the review changes it ---------------------------

#[test]
fn a_changed_file_opened_in_changes_before_the_list_shows_its_diff() {
    for line in [40, 200] {
        let (_fx, mut rt, _, _) = two_items();
        text_key(&mut rt, "2");
        deliver(&mut rt);
        open_match(&mut rt, PRICING, line);
        deliver(&mut rt);
        let with_the_list = (rt.state.main_view_mode, reading(&rt).0, reading(&rt).1);
        go_there_and_back(&mut rt);
        open_only(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Changes);
        open_match(&mut rt, PRICING, line);
        deliver(&mut rt);
        let now = (rt.state.main_view_mode, reading(&rt).0, reading(&rt).1);
        assert_eq!(now, with_the_list);
        assert_eq!(now.0, MainViewMode::Diff);
    }
}

#[test]
fn a_file_that_becomes_a_change_shows_its_diff_at_the_same_line() {
    // Read again on its tab, or while another tab shows.
    for away in [false, true] {
        let when = format!("on another tab: {away}");
        let (_fx, mut rt, _, _) = two_items();
        text_key(&mut rt, "2");
        deliver(&mut rt);
        // The committed file is no uncommitted change.
        rt.update(|s, _| s.request_target_switch(DiffTarget::UncommittedOnly));
        deliver(&mut rt);
        let changed = |s: &AppState| s.entries.iter().any(|e| e.stat.path == PRICING_TEST);
        assert!(!changed(&rt.state));
        // Opened before that is known, or it would be on All files.
        go_there_and_back(&mut rt);
        open_only(&mut rt);
        open_match(&mut rt, PRICING_TEST, 2);
        deliver(&mut rt);
        assert!(!changed(&rt.state), "{when}");
        assert_eq!(rt.state.tab(), WindowTab::Changes, "{when}");
        assert!(rt.find(crate::code_ui::REVIEW_LINE_KEY).is_some(), "{when}");
        assert_eq!(rt.state.main_view_mode, MainViewMode::Source, "{when}");
        if away {
            text_key(&mut rt, "1");
        }
        pane::edit_on_disk(&rt.state, PRICING_TEST, "it is a change now");
        text_key(&mut rt, "r");
        deliver(&mut rt);
        assert!(changed(&rt.state));
        text_key(&mut rt, "2");
        deliver(&mut rt);
        assert_eq!(rt.state.main_view_mode, MainViewMode::Diff, "{when}");
        assert_eq!(rt.state.shown_path(), Some(PRICING_TEST), "{when}");
        assert_eq!(rt.state.cursor_line(), Some((DiffSide::New, 2)), "{when}");
        assert_eq!(pane::fault_in_pane(&rt.state), None, "{when}");
    }
}

#[test]
fn a_file_of_changed_that_is_no_change_says_so_and_leads_to_the_changes() {
    type Way = fn(&mut Runtime<AppState>);
    let ways: [(&str, Way); 2] = [
        ("Esc", |rt| press(rt, Key::Escape, plain())),
        ("the button", |rt| {
            settle(rt);
            click(rt, crate::commits_ui::BACK_TO_REVIEW_KEY);
            settle(rt);
        }),
    ];
    for (way, back) in ways {
        let (_fx, mut rt, _, _) = two_items();
        text_key(&mut rt, "2");
        deliver(&mut rt);
        rt.update(|s, _| s.request_target_switch(DiffTarget::UncommittedOnly));
        deliver(&mut rt);
        go_there_and_back(&mut rt);
        open_only(&mut rt);
        open_match(&mut rt, PRICING_TEST, 2);
        deliver(&mut rt);
        assert_eq!(rt.state.main_view_mode, MainViewMode::Source, "{way}");
        assert!(drawn_text(&rt).contains("Not part of this review"), "{way}");

        back(&mut rt);
        deliver(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Changes, "{way}");
        assert_eq!(rt.state.main_view_mode, MainViewMode::Diff, "{way}");
        assert_eq!(rt.state.shown_path(), Some(PRICING), "{way}");
        assert!(rt.find(crate::code_ui::REVIEW_LINE_KEY).is_none(), "{way}");
    }
}

#[test]
fn the_source_of_a_changed_file_stays_a_source_when_the_reader_chose_it() {
    let (_fx, mut rt, _, _) = two_items();
    text_key(&mut rt, "2");
    deliver(&mut rt);
    text_key(&mut rt, "o");
    deliver(&mut rt);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Source);
    let path = rt.state.shown_path().map(str::to_string);
    for key in ["r", "1", "2"] {
        text_key(&mut rt, key);
        deliver(&mut rt);
    }
    go_there_and_back(&mut rt);
    deliver(&mut rt);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Source);
    assert_eq!(rt.state.shown_path().map(str::to_string), path);
}

// ----- What History shows, per item ------------------------------------------------------------

fn commits(s: &AppState) -> Vec<String> {
    // The ones the branch adds, and the ones it builds on.
    let own = s.history.own.iter().flat_map(|own| &own.entries);
    let rows = own.chain(&s.history.log.entries);
    rows.map(|row| row.subject.clone()).collect()
}

#[test]
fn the_filter_of_the_commits_and_the_commit_of_the_cursor_are_kept_per_item() {
    let (fx, mut rt, _items) = three_items();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    let all = commits(&rt.state);
    // The two oldest commits are under the filter.
    let word = "nothing at all";
    assert!(all.len() > 1, "{all:?}");
    let last = rt.state.history.log.entries.last().unwrap().clone();
    let of_last = last.oid.clone();
    rt.update(|s, _| s.press_commit(&of_last));
    deliver(&mut rt);
    let text = last.subject.clone();
    rt.update(move |s, _| {
        s.history.filter = rune::TextEdit::new(text);
        s.apply_commit_filter();
    });
    deliver(&mut rt);
    let filtered = commits(&rt.state);
    assert!(filtered.len() < all.len());
    for other in ["3", "2"] {
        item_key(&mut rt, other);
        deliver(&mut rt);
        assert_eq!(
            rt.state.history.filter.text, "",
            "the filter of item {other}"
        );
        assert_ne!(commits(&rt.state), filtered);
        item_key(&mut rt, "1");
        deliver(&mut rt);
        assert_eq!(rt.state.history.filter.text, last.subject);
        assert_eq!(commits(&rt.state), filtered, "after item {other}");
        assert_eq!(rt.state.history.cursor, on_commit(&last.oid));
    }
    rt.update(|s, _| {
        s.history.filter = rune::TextEdit::default();
        s.apply_commit_filter();
    });
    deliver(&mut rt);
    let cursor = rt.state.history.cursor.clone();
    item_key(&mut rt, "2");
    deliver(&mut rt);
    // Another commit comes in on top in the meantime.
    pane::git(
        &fx.config.repo_path,
        &["commit", "--allow-empty", "-m", word],
    );
    item_key(&mut rt, "1");
    deliver(&mut rt);
    assert_eq!(commits(&rt.state)[0], word);
    assert_eq!(rt.state.history.cursor, cursor);
}

#[test]
fn another_filter_of_the_commits_leaves_the_cursor_on_the_open_commit() {
    let (_fx, mut rt, _items) = three_items();
    item_key(&mut rt, "1");
    deliver(&mut rt);
    let last = listed_commits(&rt.state).pop().unwrap();
    let oid = last.clone();
    rt.update(|s, _| s.press_commit(&oid));
    deliver(&mut rt);
    let filter = |rt: &mut Runtime<AppState>, text: &'static str| {
        rt.update(move |s, _| {
            s.history.filter = rune::TextEdit::new(text);
            s.apply_commit_filter();
        });
    };
    // Back in the item, a filter is applied before its commits are read.
    item_key(&mut rt, "2");
    deliver(&mut rt);
    item_key(&mut rt, "1");
    open_only(&mut rt);
    filter(&mut rt, "no commit says this");
    deliver(&mut rt);
    assert!(listed_commits(&rt.state).is_empty());
    filter(&mut rt, "");
    deliver(&mut rt);
    assert_eq!(commit(&rt.state), Some(last.clone()));
    assert_eq!(rt.state.history.cursor, on_commit(&last));
}

// ----- The fields the frame knows ---------------------------------------------------------------

#[test]
fn every_text_field_of_a_pane_is_known_to_the_frame() {
    use std::collections::BTreeSet;
    let keys = crate::frame_ui::PANE_FIELDS.map(|(key, _)| key);
    let mut seen = BTreeSet::new();
    let mut unknown = BTreeSet::new();
    for_each_scene(&create_fixture(), true, |scene, rt| {
        for field in rt.elements().into_iter().filter(|e| e.role == "textbox") {
            let path = &field.path;
            // The rest are fields of dialogs, of Home and of Settings.
            if !path.contains("/tab-page/") {
                continue;
            }
            match keys.iter().find(|key| path.contains(**key)) {
                Some(key) => {
                    seen.insert(*key);
                }
                None => {
                    unknown.insert(format!("{path} in {scene}"));
                }
            }
        }
    });
    assert!(unknown.is_empty(), "not in PANE_FIELDS: {unknown:#?}");
    // A field no scene shows would not be found missing either.
    assert_eq!(seen, BTreeSet::from(keys), "every field shows in a scene");
}

#[test]
fn each_field_of_a_pane_is_listed_with_its_own_text() {
    let (_fx, mut rt, _, _) = two_items();
    for (at, (key, text)) in crate::frame_ui::PANE_FIELDS.into_iter().enumerate() {
        rt.update(move |s, _| {
            for (_, other) in crate::frame_ui::PANE_FIELDS {
                other(s).clear();
            }
            text(s).text = format!("field {at}");
        });
        let s = &rt.state;
        let shown = [
            (crate::TREE_FILTER_INPUT_KEY, &s.tree_filter_path),
            (crate::SEARCH_INPUT_KEY, &s.search_input),
            (COMMIT_FILTER_KEY, &s.history.filter),
            (crate::FIND_INPUT_KEY, &s.find_input),
            (crate::symbols_ui::SYMBOL_FILTER_INPUT_KEY, &s.symbol_filter),
            (crate::ASSISTANT_INPUT_KEY, &s.assistant_input),
            (crate::PUBLISH_INPUT_KEY, &s.publish_summary),
        ];
        let of_key = shown.iter().find(|(shown, _)| *shown == key);
        assert_eq!(of_key.unwrap().1.text, format!("field {at}"), "{key}");
    }
}

#[test]
fn a_worktree_pressed_on_home_while_another_review_of_it_is_resolved_is_what_comes() {
    let (_fx, mut rt, items) = three_items();
    // The comparison is on screen, read from the first working tree, whose item is closed.
    item_key(&mut rt, "1");
    deliver(&mut rt);
    item_key(&mut rt, "3");
    deliver(&mut rt);
    let id = items[0].id;
    rt.update(move |s, _| s.close_item(id));
    for asked_before in [false, true] {
        if asked_before {
            rt.update(|s, _| s.request_target_switch(DiffTarget::UncommittedOnly));
        }
        text_key(&mut rt, "Q");
        let tree = canonical(&rt.state.config.repo_path);
        rt.update(move |s, _| s.open_worktree_from_home(&tree));
        deliver(&mut rt);
        assert!(!rt.state.home.open, "asked before: {asked_before}");
        assert_eq!(rt.state.config.target, DiffTarget::default());
        assert_eq!(active(&rt.state).title.name, "feat/safe-discount");
        item_key(&mut rt, "2");
        deliver(&mut rt);
        assert_eq!(active(&rt.state).id, items[2].id);
        let branch = rt
            .state
            .open_items
            .items()
            .iter()
            .map(|item| item.id)
            .max()
            .unwrap();
        rt.update(move |s, _| s.close_item(branch));
    }
}
