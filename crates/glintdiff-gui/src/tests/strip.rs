//! The two widths of the strip: the icons, and the icons with their names.

use std::path::Path;

use super::changes::{git_in, window_of};
use super::open_items::{active, id_of, open_work_fixture, read_at, reading};
use super::*;
use crate::focus_ui::NAV_PANE_KEY;
use crate::frame_ui::WindowTab;
use crate::preview::DIFF_SCROLL_KEY;
use crate::strip_ui::{STRIP_KEY, STRIP_SHORTCUT, STRIP_SWITCH_KEY, STRIP_WIDTH, open_item_key};

fn width(rt: &Runtime<AppState>) -> f32 {
    element_rect(rt, STRIP_KEY)[2]
}

/// The window gets another width.
pub(super) fn resize(rt: &mut Runtime<AppState>, width: f32) {
    rt.viewport.0 = width;
    rt.update(|_, _| ());
    rest(rt);
}

/// `⇧⌘B`.
fn switch_by_key(rt: &mut Runtime<AppState>) {
    let mods = Mods {
        shift: true,
        ..command()
    };
    press(rt, Key::Text("b".into()), mods);
    rest(rt);
}

/// What is written in the element `key`, from the top to the bottom.
fn read_in(rt: &Runtime<AppState>, key: &str) -> Vec<String> {
    let path = element_path(rt, key).unwrap_or_else(|| panic!("no element {key}"));
    let mut texts: Vec<(f32, f32, String)> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.path.starts_with(&format!("{path}/")))
        .filter_map(|e| Some((e.rect[1], e.rect[0], e.text?)))
        .filter(|(_, _, text)| !text.trim().is_empty())
        .collect();
    texts.sort_by(|a, b| a.partial_cmp(b).unwrap());
    texts.into_iter().map(|(_, _, text)| text).collect()
}

fn wide(fx: &Fixture) -> Runtime<AppState> {
    let mut rt = window_of(fx);
    click(&mut rt, STRIP_SWITCH_KEY);
    rest(&mut rt);
    assert!(rt.state.strip_expanded());
    rt
}

/// Opens the working tree `folder` as a reader does from the switcher.
fn open(rt: &mut Runtime<AppState>, folder: &Path) {
    let folder = folder.to_path_buf();
    rt.update(|s, _| s.open_worktree_repository(folder));
    rest(rt);
}

#[test]
fn two_repositories_on_one_branch_and_two_worktrees_of_one_can_be_told_apart() {
    let dir = tempfile::tempdir().unwrap();
    let repository = |parent: &str, name: &str| {
        let parent = dir.path().join(parent);
        std::fs::create_dir_all(&parent).unwrap();
        scratch_repository(&parent, name, "feat/totals", PRICING, None)
    };
    let shop = repository("work", "shop");
    let forge = repository("work", "forge");
    let old_shop = repository("archive", "shop");
    // One branch in two worktrees.
    let second = dir.path().join("forge-review");
    let to = second.to_str().unwrap();
    git_in(&forge, &["worktree", "add", "--force", to, "feat/totals"]);

    let mut rt = polled_window(AppState::from_config(repo_config(&shop), false));
    rest(&mut rt);
    open(&mut rt, &forge);
    let texts = |rt: &Runtime<AppState>| -> Vec<Vec<String>> {
        let ids = rt.state.open_items.items().iter().map(|item| item.id);
        ids.map(|id| read_in(rt, &open_item_key(id))).collect()
    };
    // Only the names of the repositories differ, and that is enough.
    click(&mut rt, STRIP_SWITCH_KEY);
    rest(&mut rt);
    assert_eq!(
        texts(&rt),
        [["shop", "feat/totals"], ["forge", "feat/totals"]]
    );

    open(&mut rt, &second);
    open(&mut rt, &old_shop);
    assert_eq!(
        texts(&rt),
        [
            ["shop", "feat/totals", "in work"],
            // Its folder is called as the repository is, which the first line says.
            ["forge", "feat/totals", ""],
            ["forge", "feat/totals", "in forge-review"],
            ["shop", "feat/totals", "in archive"],
        ]
        .map(|lines| lines
            .into_iter()
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>())
    );

    // With the icons alone the tooltip and the name say the same, the repository first.
    let spoken = |rt: &Runtime<AppState>| -> Vec<String> {
        let items = rt.state.open_items.items().iter();
        items
            .map(|item| {
                let key = open_item_key(item.id);
                let (role, name, _) = accessible(rt, &key);
                assert_eq!(role, "button");
                let help = help_of_key(rt, &key).unwrap();
                assert!(help.starts_with(&name), "{help} for {name}");
                name
            })
            .collect()
    };
    let named = spoken(&rt);
    click(&mut rt, STRIP_SWITCH_KEY);
    rest(&mut rt);
    assert_eq!(width(&rt), STRIP_WIDTH);
    assert_eq!(spoken(&rt), named);
    for (name, starts) in named.iter().zip([
        "shop, feat/totals, in work",
        "forge, feat/totals",
        "forge, feat/totals, in forge-review",
        "shop, feat/totals, in archive",
    ]) {
        assert!(name.starts_with(starts), "{name}");
    }
    let mut each = named.clone();
    each.sort();
    each.dedup();
    assert_eq!(each.len(), 4, "{named:?}");

    // Without the other one its folder says nothing any more.
    let last = active(&rt.state).id;
    rt.update(|s, _| s.close_item(last));
    rest(&mut rt);
    assert_eq!(rt.state.open_items.items()[0].folder, None);
}

#[test]
fn an_item_says_its_repository_and_what_is_open_whatever_its_kind() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.sample_items_for_scene();
    let mut rt = polled_window(state);
    rest(&mut rt);
    click(&mut rt, STRIP_SWITCH_KEY);
    rest(&mut rt);
    let of = |rt: &Runtime<AppState>, name: &str| {
        read_in(rt, &open_item_key(id_of(&rt.state, name))).join(" / ")
    };
    let retry = "Retry failed webhooks with backoff";
    assert_eq!(of(&rt, retry), format!("acme-platform / #412 / {retry}"));
    assert_eq!(of(&rt, "3f2c1ab"), "acme-platform / 3f2c1ab");
    assert_eq!(of(&rt, "release/2.4"), "acme-platform / release/2.4");
    // Home, + and Settings have their names, and the tooltips are what they were.
    for (key, name) in [
        ("btn-home", "Home"),
        ("btn-open-more", "Open something else"),
        ("btn-settings", "Settings"),
        (STRIP_SWITCH_KEY, "Collapse"),
    ] {
        assert_eq!(read_in(&rt, key), [name]);
        let (role, spoken, _) = accessible(&rt, key);
        assert_eq!(role, "button");
        assert!(spoken.starts_with(name), "{key}: {spoken}");
    }
    // Nothing is drawn over the edge of the strip, however long it is.
    let edge = width(&rt);
    let strip = element_path(&rt, STRIP_KEY).unwrap();
    for e in rt.elements() {
        if e.path.starts_with(&strip) && !e.exiting {
            assert!(e.rect[0] + e.rect[2] <= edge + 0.5, "{:?}", e.path);
        }
    }

    click(&mut rt, STRIP_SWITCH_KEY);
    rest(&mut rt);
    assert_eq!(of(&rt, retry), "412");
    let (_, name, _) = accessible(&rt, &open_item_key(id_of(&rt.state, retry)));
    assert!(name.starts_with("acme-platform #412, Retry"), "{name}");
}

#[test]
fn the_button_the_key_and_the_palette_switch_the_width() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    assert!(!rt.state.strip_expanded(), "icons for who chose nothing");
    assert_eq!(width(&rt), STRIP_WIDTH);
    let place = |rt: &Runtime<AppState>| {
        let [x, y, _, h] = element_rect(rt, STRIP_SWITCH_KEY);
        (x, y, h)
    };
    let (collapsed, home) = (place(&rt), element_rect(&rt, "btn-home"));
    let hidden = help_of_key(&rt, STRIP_SWITCH_KEY).unwrap();
    assert_eq!(hidden, format!("Expand the strip ({STRIP_SHORTCUT})"));

    click(&mut rt, STRIP_SWITCH_KEY);
    rest(&mut rt);
    let expanded = width(&rt);
    assert!(expanded > 200.0);
    assert_eq!(place(&rt), collapsed, "the button moved");
    assert_eq!(element_rect(&rt, "btn-home")[..2], home[..2]);
    let shown = help_of_key(&rt, STRIP_SWITCH_KEY).unwrap();
    assert_eq!(shown, format!("Collapse the strip ({STRIP_SHORTCUT})"));
    click(&mut rt, STRIP_SWITCH_KEY);
    rest(&mut rt);
    assert_eq!(width(&rt), STRIP_WIDTH);

    // The key, also over Home and Settings and from a field, which keeps the keyboard.
    switch_by_key(&mut rt);
    assert_eq!(width(&rt), expanded);
    rt.update(|s, _| s.toggle_home());
    rest(&mut rt);
    switch_by_key(&mut rt);
    assert_eq!(width(&rt), STRIP_WIDTH);
    assert!(rt.state.home.open);
    rt.update(|s, _| s.toggle_home());
    rest(&mut rt);
    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::OpenSettings));
    rest(&mut rt);
    assert!(rt.state.settings.open);
    switch_by_key(&mut rt);
    assert_eq!(width(&rt), expanded);
    assert!(rt.state.settings.open);
    press(&mut rt, Key::Escape, plain());
    rest(&mut rt);
    click(&mut rt, crate::TREE_FILTER_INPUT_KEY);
    rest(&mut rt);
    assert!(field_has_focus(&rt, crate::TREE_FILTER_INPUT_KEY));
    switch_by_key(&mut rt);
    assert_eq!(width(&rt), STRIP_WIDTH);
    assert!(field_has_focus(&rt, crate::TREE_FILTER_INPUT_KEY));
    assert_eq!(rt.state.tree_filter_path.text, "");

    // The file list has the key without `⇧`, and nothing changes behind a dialog.
    let list = rt.state.panes().list.is_some();
    switch_by_key(&mut rt);
    assert_eq!(rt.state.panes().list.is_some(), list);
    rt.update(|s, _| s.open_about_modal());
    rest(&mut rt);
    switch_by_key(&mut rt);
    assert_eq!(width(&rt), expanded);
    press(&mut rt, Key::Escape, plain());
    rest(&mut rt);

    // The palette names the key with it.
    press(&mut rt, Key::Text("k".into()), command());
    for c in "collapse the strip".chars() {
        window_key(&mut rt, Key::Text(c.to_string()), plain());
    }
    let first = rt.state.filtered_palette_entries().remove(0);
    assert_eq!(first.label, "Expand or Collapse the Strip");
    assert!(drawn_text(&rt).contains(STRIP_SHORTCUT));
    press(&mut rt, Key::Enter, plain());
    rest(&mut rt);
    assert_eq!(width(&rt), STRIP_WIDTH);
}

#[test]
fn every_button_of_the_wide_strip_is_pressed_from_the_keyboard() {
    let (fx, linked) = open_work_fixture();
    let mut rt = window_of(&fx);
    open(&mut rt, &linked);
    let first = rt.state.open_items.items()[0].id;
    for expanded in [false, true] {
        rt.update(move |s, _| {
            if s.strip_expanded() != expanded {
                s.toggle_strip();
            }
        });
        rest(&mut rt);
        let enter = |rt: &mut Runtime<AppState>, key: String| {
            let of_key = key.clone();
            rt.update(move |_, tx| tx.focus_when_shown(&of_key, true));
            frames(rt);
            assert_eq!(focused_element_path(rt), element_path(rt, &key), "{key}");
            window_key(rt, Key::Enter, plain());
            rest(rt);
        };
        let second = active(&rt.state).id;
        enter(&mut rt, open_item_key(first));
        assert_eq!(active(&rt.state).id, first);
        enter(&mut rt, open_item_key(second));
        assert_eq!(active(&rt.state).id, second);
        enter(&mut rt, "btn-open-more".into());
        assert!(rt.state.open_pr.open);
        press(&mut rt, Key::Escape, plain());
        rest(&mut rt);
        enter(&mut rt, "btn-settings".into());
        assert!(rt.state.settings.open);
        press(&mut rt, Key::Escape, plain());
        rest(&mut rt);
        enter(&mut rt, "btn-home".into());
        assert!(rt.state.home.open);
        enter(&mut rt, "btn-home".into());
        assert!(!rt.state.home.open);
        enter(&mut rt, STRIP_SWITCH_KEY.into());
        assert_ne!(rt.state.strip_expanded(), expanded);
        // The button is another one to look at, and still has the keyboard.
        let button = element_path(&rt, STRIP_SWITCH_KEY);
        assert_eq!(focused_element_path(&rt), button);
    }
}

#[test]
fn the_width_is_as_it_was_left_at_the_next_start_and_in_another_review() {
    use glintdiff_core::config_paths::{ConfigPaths, PathEnv};
    use glintdiff_core::window_layout::WindowLayout;

    let (fx, linked) = open_work_fixture();
    let home = tempfile::tempdir().unwrap();
    let paths = ConfigPaths::from_env(&PathEnv {
        home: Some(home.path().to_path_buf()),
        system_state_dir: Some(home.path().to_path_buf()),
        ..PathEnv::default()
    });
    let file = paths.window_layout_file().unwrap().to_path_buf();
    let start = || {
        let mut state = AppState::from_config(fx.config.clone(), false);
        state.config_paths = paths.clone();
        let mut rt = polled_window(state.with_window_layout());
        rest(&mut rt);
        rt
    };

    let mut rt = start();
    assert!(!rt.state.strip_expanded());
    rt.state.finish_window_layout();
    assert!(!file.exists(), "nothing was chosen");

    let mut rt = start();
    switch_by_key(&mut rt);
    open(&mut rt, &linked);
    assert_eq!(active(&rt.state).title.name, "feat/linked");
    assert!(rt.state.strip_expanded());
    // A narrow window has no room for it, which is no choice.
    resize(&mut rt, 760.0);
    assert!(!rt.state.strip_expanded());
    rt.state.finish_window_layout();
    let left = WindowLayout::load(&file);
    assert!(left.strip_expanded && left.outline_shown);

    let mut rt = start();
    assert!(rt.state.strip_expanded());
    click(&mut rt, STRIP_SWITCH_KEY);
    rest(&mut rt);
    rt.state.finish_window_layout();
    assert!(!start().state.strip_expanded());
}

#[test]
fn a_narrow_window_shows_the_icons_until_the_names_are_asked_for_there() {
    let fx = create_fixture();
    let mut rt = wide(&fx);
    let expanded = width(&rt);
    resize(&mut rt, 900.0);
    assert_eq!(width(&rt), STRIP_WIDTH);
    resize(&mut rt, 1320.0);
    assert_eq!(width(&rt), expanded, "there is room again");

    // By hand, which holds while the window stays narrow, whatever opens in it.
    resize(&mut rt, 900.0);
    click(&mut rt, STRIP_SWITCH_KEY);
    rest(&mut rt);
    assert!(rt.state.strip_expanded());
    for by in [860.0, 940.0] {
        resize(&mut rt, by);
        click(&mut rt, crate::changes_ui::COMMENTS_BUTTON_KEY);
        rest(&mut rt);
        assert!(rt.state.strip_expanded(), "{by} wide");
    }
    // With the room and without it again it is as in the first place.
    resize(&mut rt, 1320.0);
    assert!(rt.state.strip_expanded());
    resize(&mut rt, 900.0);
    assert!(!rt.state.strip_expanded());

    // Collapsed by hand there is collapsed for good.
    click(&mut rt, STRIP_SWITCH_KEY);
    rest(&mut rt);
    click(&mut rt, STRIP_SWITCH_KEY);
    rest(&mut rt);
    resize(&mut rt, 1320.0);
    assert!(!rt.state.strip_expanded());
}

#[test]
fn a_panel_beside_the_diff_never_changes_the_strip() {
    let fx = create_fixture();
    for window in [1320.0, 1200.0, 1100.0, 1000.0] {
        let mut rt = wide(&fx);
        resize(&mut rt, window);
        let before = width(&rt);
        for button in [
            crate::changes_ui::COMMENTS_BUTTON_KEY,
            crate::panel_toggle::SidePanel::Navigator.toggle_key(),
            crate::changes_ui::COMMENTS_BUTTON_KEY,
            crate::panel_toggle::SidePanel::Navigator.toggle_key(),
        ] {
            click(&mut rt, button);
            rest(&mut rt);
            assert_eq!(width(&rt), before, "{window} wide, {button}");
        }
    }
}

#[test]
fn a_switch_moves_neither_the_reader_nor_the_keyboard() {
    let (fx, _) = open_work_fixture();
    for window in [1320.0, 1000.0] {
        let mut rt = window_of(&fx);
        resize(&mut rt, window);
        // One layout at both widths of the pane, whose rows are other rows otherwise.
        text_key(&mut rt, "s");
        rest(&mut rt);
        read_at(&mut rt, DIFF_SCROLL_KEY, 220);
        rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
        rest(&mut rt);
        let (place, keyboard) = (reading(&rt), focused_element_path(&rt));
        for _ in 0..2 {
            switch_by_key(&mut rt);
            assert_eq!(reading(&rt), place, "{window} wide");
            assert_eq!(focused_element_path(&rt), keyboard, "{window} wide");
            click(&mut rt, STRIP_SWITCH_KEY);
            rest(&mut rt);
            assert_eq!(reading(&rt), place, "{window} wide, by mouse");
            // A press leaves the keys with the pane that had them.
            assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
            text_key(&mut rt, "j");
            assert_eq!(rt.state.cursor_line(), Some((DiffSide::New, 221)));
            text_key(&mut rt, "k");
            rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
            rest(&mut rt);
        }
        // The list has it as well, where the names leave room for the list.
        if window > 1200.0 {
            rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
            rest(&mut rt);
            switch_by_key(&mut rt);
            let list = element_path(&rt, NAV_PANE_KEY);
            assert_eq!(focused_element_path(&rt), list);
        }
    }
}

/// The names take the room of the list in a narrow window: the keyboard it had goes to the file,
/// and not to nowhere.
#[test]
fn the_keyboard_of_a_list_that_gives_way_to_the_names_goes_to_the_file() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    resize(&mut rt, 1100.0);
    rt.update(|s, tx| {
        s.inspector_open = true;
        s.focus_pane(FocusPane::Files, tx);
    });
    rest(&mut rt);
    assert!(rt.state.panes().list.is_some());
    switch_by_key(&mut rt);
    assert!(rt.state.strip_expanded());
    assert!(rt.state.panes().list.is_none());
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    let pane = element_path(&rt, rt.state.pane_element_key(FocusPane::Diff));
    assert_eq!(focused_element_path(&rt), pane);
}

#[test]
fn reduced_motion_changes_the_width_at_once() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    rt.set_system_reduced_motion(true);
    frames(&mut rt);
    let presented = |rt: &Runtime<AppState>| rt.presented(STRIP_KEY).unwrap().0[2];
    assert_eq!(presented(&rt), STRIP_WIDTH);
    rt.update(|s, _| s.toggle_strip());
    rt.frame(1.0 / 60.0);
    assert_eq!(presented(&rt), rt.state.strip_width());
}

/// The strip names the repository of what is open, right below the title bar.
#[test]
fn the_title_bar_does_not_say_the_repository_twice() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    let title = rt.state.open_title().unwrap();
    let name = "titlebar-name";
    assert!(read_in(&rt, name).contains(&title.repository));
    let spoken = accessible(&rt, name).1;
    switch_by_key(&mut rt);
    let shown = read_in(&rt, name);
    assert!(shown.contains(&title.name), "{shown:?}");
    assert!(!shown.contains(&title.repository), "{shown:?}");
    assert_eq!(accessible(&rt, name).1, spoken);
    // Over every tab alike.
    for tab in WindowTab::ALL {
        rt.update(|s, tx| s.show_tab(tab, Some(tx)));
        rest(&mut rt);
        assert_eq!(read_in(&rt, name), shown, "{tab:?}");
    }
}
