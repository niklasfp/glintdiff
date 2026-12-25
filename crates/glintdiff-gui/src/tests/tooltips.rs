//! Tooltips: beside what they are for, only when the mouse asks, and readable.

use super::commits::to_commits;
use super::*;
use crate::NavViewMode;
use crate::review_bar::{REVIEW_BAR_KEY, REVIEW_BAR_TOOLTIP_KEY};
use crate::theme::GuiTheme;

type Rt = Runtime<AppState>;

const FOLDER: &str = "crates/a_long_folder_name/with_another/and_one_more/source";

/// A review with more files in one deep folder than its list has room for, all of one commit.
fn deep_fixture() -> Fixture {
    let fx = create_fixture();
    let folder = fx.config.repo_path.join(FOLDER);
    std::fs::create_dir_all(&folder).unwrap();
    for n in 0..60 {
        std::fs::write(folder.join(format!("file_{n:02}.rs")), "fn a() {}\n").unwrap();
    }
    super::changes::git_in(&fx.config.repo_path, &["add", "-A"]);
    super::changes::git_in(&fx.config.repo_path, &["commit", "-qm", "many files"]);
    fx
}

/// A window as the app opens one, on macOS too, where the host asks for the system's tooltips.
fn window(state: AppState, size: (f32, f32)) -> Rt {
    let mut rt = Runtime::new(state, view, size, Env::new(true, 2.0));
    rt.on_key = Some(handle_key);
    rt.poll = Some(crate::poll_state);
    #[cfg(target_os = "macos")]
    rt.set_native_help(true);
    settle(&mut rt);
    rt
}

fn deep_window(fx: &Fixture) -> Rt {
    window(
        AppState::from_config(fx.config.clone(), false),
        (1320.0, 820.0),
    )
}

fn wait(rt: &mut Rt, seconds: f32) {
    for _ in 0..(seconds * 60.0) as usize {
        rt.frame(1.0 / 60.0);
    }
}

/// `help` without the places where a line may end.
fn plain_text(help: &str) -> String {
    help.replace('\u{200b}', "")
}

fn tooltip(rt: &Rt) -> Option<(String, [f32; 4])> {
    rt.help_tooltip()
        .map(|(text, rect)| (plain_text(text), rect))
}

/// The row whose tooltip says `path`, and the middle of its left half.
fn row_of(rt: &Rt, path: &str) -> ([f32; 4], (f32, f32)) {
    let elements = rt.elements();
    let row = elements
        .iter()
        .find(|e| {
            !e.exiting
                && e.help
                    .as_deref()
                    .is_some_and(|help| plain_text(help) == path)
        })
        .unwrap_or_else(|| panic!("no row for {path}"));
    let [x, y, w, h] = row.rect;
    (row.rect, (x + w / 3.0, y + h / 2.0))
}

/// The tooltip is just below `[x, y, w, h]`, or above it, and whole in the window.
fn assert_beside(rt: &Rt, tip: [f32; 4], [_, y, _, h]: [f32; 4], case: &str) {
    let [left, top, wide, tall] = tip;
    let below = (top - (y + h) - 6.0).abs() <= 1.0;
    let above = (y - (top + tall) - 6.0).abs() <= 1.0;
    assert!(below || above, "{case}: {tip:?} is not beside {y} + {h}");
    let (width, height) = rt.viewport;
    assert!(
        left >= 0.0 && top >= 0.0 && left + wide <= width && top + tall <= height,
        "{case}: {tip:?} is not in the window"
    );
}

#[test]
fn a_row_of_a_list_has_its_tooltip_just_below_it() {
    let fx = deep_fixture();
    let mut rt = deep_window(&fx);
    for side in ["2", "3"] {
        if side == "3" {
            to_commits(&mut rt);
        }
        rt.pointer_move(700.0, 10.0);
        settle(&mut rt);
        for n in [4, 9] {
            let path = format!("{FOLDER}/file_{n:02}.rs");
            let (row, (x, y)) = row_of(&rt, &path);
            rt.pointer_move(x, y);
            wait(&mut rt, 0.4);
            assert_eq!(tooltip(&rt), None, "it waits for the mouse to rest");
            wait(&mut rt, 0.3);
            let (text, at) = tooltip(&rt).expect("a tooltip");
            assert_eq!(text, path);
            assert_beside(&rt, at, row, side);
            assert!(at[1] > row[1], "{side}: there is room below");
        }
    }
}

/// Whatever has a tooltip has it beside itself, on every page and at both ends of the widths.
fn every_tooltip_is_beside_its_element(scenes: &[&str]) {
    let fx = create_fixture();
    for name in scenes {
        for size in [(1320.0, 820.0), (760.0, 600.0)] {
            let mut state = AppState::from_config(fx.config.clone(), false);
            let (_, scene) = SCENES.iter().find(|(scene, _)| scene == name).unwrap();
            scene(&mut state);
            let mut rt = window(state, size);
            let mut spots: Vec<(f32, f32)> = Vec::new();
            for e in rt.elements() {
                let [x, y, w, h] = e.visible;
                if e.help.is_some() && !e.exiting && w > 4.0 && h > 4.0 {
                    spots.push((x + w / 2.0, y + h / 2.0));
                }
            }
            let mut shown = 0;
            for &(x, y) in &spots {
                rt.pointer_move(1.0, 1.0);
                rt.frame(1.0 / 60.0);
                rt.pointer_move(x, y);
                rt.frame(1.0 / 60.0);
                for _ in 0..4 {
                    rt.frame(0.2);
                }
                let Some((text, tip)) = tooltip(&rt) else {
                    continue;
                };
                shown += 1;
                let case = format!("{name} {size:?} {text}");
                let of = rt.elements().into_iter().find(|e| {
                    let [left, top, w, h] = e.rect;
                    e.help
                        .as_deref()
                        .is_some_and(|help| plain_text(help) == text)
                        && (left..=left + w).contains(&x)
                        && (top..=top + h).contains(&y)
                });
                let of = of.unwrap_or_else(|| panic!("{case}: of nothing under the mouse"));
                assert_beside(&rt, tip, of.rect, &case);
            }
            // Home covers a review, whose controls have none then.
            let least = if name == &"home" {
                4
            } else {
                spots.len() * 8 / 10
            };
            assert!(
                shown > least.max(4),
                "{name} {size:?}: {shown} of {}",
                spots.len()
            );
        }
    }
}

#[test]
fn every_tooltip_of_the_changes_and_the_overview_is_beside_its_element() {
    every_tooltip_is_beside_its_element(&["diff", "outline", "overview"]);
}

#[test]
fn every_tooltip_of_the_commits_and_all_files_is_beside_its_element() {
    every_tooltip_is_beside_its_element(&["commits", "repo-view"]);
}

#[test]
fn every_tooltip_of_home_and_the_strip_is_beside_its_element() {
    every_tooltip_is_beside_its_element(&["home", "open-items", "strip-expanded"]);
}

/// What takes a tooltip away, and that only the mouse brings one back: whatever comes to lie
/// under a mouse that stands still has none.
#[test]
fn a_tooltip_goes_with_what_changes_and_comes_back_only_with_the_mouse() {
    let fx = deep_fixture();
    type Step = fn(&mut Rt, (f32, f32));
    let steps: [(&str, Step); 6] = [
        ("the wheel", |rt, (x, y)| rt.wheel(x, y, -110.0)),
        ("a key", |rt, _| text_key(rt, "z")),
        ("the next row by key", |rt, _| text_key(rt, "j")),
        ("a press", |rt, (x, y)| {
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        }),
        ("another order", |rt, _| {
            rt.update(|s, _| s.set_list_order(NavViewMode::DirectoryTree));
        }),
        ("rows that go", |rt, _| {
            rt.update(|s, _| {
                s.entries.retain(|e| !e.stat.path.ends_with("file_04.rs"));
                s.nav_rows_changed();
            });
        }),
    ];
    for (what, step) in steps {
        let mut rt = deep_window(&fx);
        let (_, at) = row_of(&rt, &format!("{FOLDER}/file_04.rs"));
        rt.pointer_move(at.0, at.1);
        wait(&mut rt, 1.0);
        assert!(tooltip(&rt).is_some(), "{what}");
        step(&mut rt, at);
        rt.frame(1.0 / 60.0);
        assert_eq!(tooltip(&rt), None, "{what}: it goes at once");
        // The frames a window draws, and one it is woken for much later.
        for frame in [1.0 / 60.0; 90].into_iter().chain([0.6, 5.0, 0.6, 0.6]) {
            rt.frame(frame);
            assert_eq!(tooltip(&rt), None, "{what}: the mouse stood still");
        }
        // Another row whose name is cut: in a tree, whose rows are only names, a button.
        let elements = rt.elements();
        let other = elements.iter().find(|e| {
            let [x, y, _, h] = e.rect;
            let away = !(y..y + h).contains(&at.1);
            !e.exiting && e.help.is_some() && away && x > 230.0 && e.visible == e.rect
        });
        let [x, y, w, h] = other.expect("something else with a tooltip").rect;
        rt.pointer_move(x + w / 2.0, y + h / 2.0);
        wait(&mut rt, 1.0);
        assert!(tooltip(&rt).is_some(), "{what}: the mouse moved");
    }
}

/// A commit opened under a mouse that stood still for long, with no frame drawn meanwhile.
#[test]
fn rows_that_open_under_a_still_mouse_have_no_tooltip() {
    let fx = deep_fixture();
    let mut rt = deep_window(&fx);
    to_commits(&mut rt);
    let path = format!("{FOLDER}/file_04.rs");
    let (_, at) = row_of(&rt, &path);
    rt.update(|s, _| s.show_commit("HEAD~1".into(), None));
    settle(&mut rt);
    rt.pointer_move(at.0, at.1);
    rt.frame(1.0 / 60.0);
    rt.frame(20.0);
    rt.update(|s, _| s.show_commit("HEAD".into(), None));
    for frame in [1.0 / 60.0; 60].into_iter().chain([0.6, 0.6]) {
        rt.frame(frame);
        assert_eq!(tooltip(&rt), None);
    }
    row_of(&rt, &path);
    rt.pointer_move(at.0 + 5.0, at.1);
    wait(&mut rt, 1.0);
    assert_eq!(tooltip(&rt).expect("the mouse moved").0, path);
}

/// The buttons above a field have their tooltip below them, where the field is: it goes with
/// the first letter and stays away while the reader types.
#[test]
fn no_tooltip_covers_what_is_typed() {
    let fx = deep_fixture();
    let mut rt = deep_window(&fx);
    text_key(&mut rt, "g");
    text_key(&mut rt, "F");
    settle(&mut rt);
    let field = element_rect(&rt, crate::TREE_FILTER_INPUT_KEY);
    let (x, y) = rt.find("side-commits").expect("above the field");
    rt.pointer_move(x, y);
    wait(&mut rt, 1.0);
    assert!(tooltip(&rt).is_some());
    for letter in ["f", "i", "l", "e"] {
        text_key(&mut rt, letter);
        for frame in [1.0 / 60.0; 45] {
            rt.frame(frame);
            assert_eq!(tooltip(&rt), None, "after {letter}, over {field:?}");
        }
    }
    assert_eq!(rt.state.tree_filters.path, "file");
}

#[test]
fn a_long_text_goes_on_in_the_next_line_and_stays_in_the_window() {
    let fx = create_fixture();
    let deep = format!("{}/the_file_at_the_end.rs", ["folder_of_it"; 24].join("/"));
    for (size, font) in [
        ((760.0, 600.0), 13.0),
        ((760.0, 600.0), 20.0),
        ((1320.0, 820.0), 13.0),
    ] {
        let mut config = glintdiff_core::config::AppConfig::default();
        config.ui.fonts.interface.size = font;
        let mut rt = window(font_app(&fx, config), size);
        let path = deep.clone();
        rt.update(move |s, _| {
            s.entries[0].stat.path = path;
            s.nav_rows_changed();
        });
        settle(&mut rt);
        let (_, (x, y)) = row_of(&rt, &deep);
        rt.pointer_move(x, y);
        wait(&mut rt, 1.0);
        let (text, tip) = tooltip(&rt).expect("a tooltip");
        assert_eq!(text, deep);
        // Measured now: the list can still have settled when the mouse came.
        assert_beside(&rt, tip, row_of(&rt, &deep).0, "long");
        let lines = tip[3] / (font * 1.6);
        assert!(lines >= 1.5, "{tip:?}: it is one line");
    }
}

#[test]
fn a_tooltip_is_readable_in_every_theme() {
    use glintdiff_core::theme::{BUILTIN_THEME_IDS, Theme};
    let fx = create_fixture();
    let state = app_with_default_config(&fx);
    for id in BUILTIN_THEME_IDS {
        let core = Theme::builtin(id).unwrap();
        let theme = GuiTheme::from_core(&core);
        let look = crate::tooltips::look(&state, &theme, &theme.kit(), 1320.0);
        let (fill, drawn) = match core.is_dark() {
            true => (core.chrome.bar, theme.bar),
            false => (core.chrome.bg, theme.bg),
        };
        assert_eq!((look.ink, look.fill), (theme.ink, drawn), "{id}");
        let contrast = core.chrome.ink.contrast_ratio(fill);
        assert!(contrast >= 4.5, "{id}: {contrast}");
        assert_eq!(look.fill.a, 1.0, "{id}");
    }
}

/// A row of Home has a card that says what it is; no tooltip lies over that.
#[test]
fn a_row_with_a_card_has_no_tooltip_over_it() {
    let mut state = AppState::from_config(create_fixture().config, false);
    let (_, scene) = SCENES.iter().find(|(scene, _)| *scene == "home").unwrap();
    scene(&mut state);
    let mut rt = window(state, (1320.0, 820.0));
    let elements = rt.elements();
    let mut rows = elements.iter().rev().filter(|e| {
        e.key
            .as_deref()
            .is_some_and(|key| key.starts_with("home-row-"))
            && e.help.is_some()
    });
    let [x, y, w, h] = rows.next().expect("a row").rect;
    rt.pointer_move(x + w / 2.0, y + h / 2.0);
    rt.frame(1.0 / 60.0);
    std::thread::sleep(glintdiff_core::link_preview::DWELL);
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
        assert_eq!(tooltip(&rt), None);
    }
    assert!(rt.find(crate::link_card_ui::LINK_CARD_KEY).is_some());
}

/// The text of the review bar is drawn by the bar itself, and goes by the same rules.
#[test]
fn the_text_of_the_bar_goes_with_a_key_a_press_and_another_state() {
    let fx = deep_fixture();
    type Step = fn(&mut Rt, (f32, f32));
    let steps: [(&str, Step); 3] = [
        ("a key", |rt, _| text_key(rt, "j")),
        ("a press", |rt, (x, y)| {
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        }),
        ("another state", |rt, _| {
            rt.update(|s, _| {
                s.entries[0].status = glintdiff_core::store::DerivedStatus::Reviewed;
                s.nav_rows_changed();
            });
        }),
    ];
    for (what, step) in steps {
        let mut rt = deep_window(&fx);
        let [x, y, w, h] = element_rect(&rt, REVIEW_BAR_KEY);
        let at = (x + w * 0.4, y + h / 2.0);
        rt.pointer_move(at.0, at.1);
        settle(&mut rt);
        assert!(rt.find(REVIEW_BAR_TOOLTIP_KEY).is_some(), "{what}");
        step(&mut rt, at);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.find(REVIEW_BAR_TOOLTIP_KEY).is_none(), "{what}: it goes");
        rt.pointer_move(at.0 + 4.0, at.1);
        settle(&mut rt);
        assert!(
            rt.find(REVIEW_BAR_TOOLTIP_KEY).is_some(),
            "{what}: the mouse moved"
        );
    }
}

/// Whatever is long in a repository, a tooltip can end its line there, in every scene: a path
/// has no place of its own for that and would run out of the window.
#[test]
fn no_tooltip_of_any_scene_is_one_line_that_cannot_end() {
    let fx = create_fixture();
    let repo = &fx.config.repo_path;
    let folder = format!("src/{}", ["a_folder_of_some_length"; 5].join("/"));
    std::fs::create_dir_all(repo.join(&folder)).unwrap();
    let long = "one_name_that_goes_on_for_longer_than_any_line_of_a_tooltip_has_room_for";
    let text = format!("pub fn {long}() {{}}\n");
    std::fs::write(repo.join(format!("{folder}/{long}.rs")), &text).unwrap();
    std::fs::write(repo.join(format!("{folder}/{long}_too.rs")), &text).unwrap();
    super::changes::git_in(repo, &["branch", "-m", &format!("feat/{long}")]);
    super::changes::git_in(repo, &["add", "-A"]);
    super::changes::git_in(repo, &["commit", "-qm", &format!("add {long}")]);
    let mut seen = 0;
    let mut found = std::collections::BTreeMap::<String, Vec<&str>>::new();
    let mut look = |scene: &'static str, rt: &mut Rt| {
        for e in rt.elements() {
            let help = e.help.as_deref().unwrap_or_default();
            seen += usize::from(help.contains(crate::tooltips::MAY_END));
            let parts = help.split(|c: char| c.is_whitespace() || c == crate::tooltips::MAY_END);
            if parts.map(|part| part.chars().count()).max() > Some(41) {
                let key = e.key.as_deref().unwrap_or("(no key)");
                found
                    .entry(format!("{key}: {help}"))
                    .or_default()
                    .push(scene);
            }
        }
    };
    for_each_scene(&fx, true, &mut look);
    // The scenes before this one leave a review without the long path.
    let unread = "file-not-read";
    let mut state = AppState::from_config(fx.config.clone(), false);
    scene_named(unread)(&mut state);
    let mut rt = window(state, (1320.0, 820.0));
    let key = Some(crate::unread_file::PATH_KEY);
    let path = rt.elements().into_iter().find(|e| e.key.as_deref() == key);
    let help = path.expect("the path").help.unwrap_or_default();
    assert!(help.replace(crate::tooltips::MAY_END, "").contains(long));
    look(unread, &mut rt);
    assert!(found.is_empty(), "{found:#?}");
    assert!(seen > 50, "{seen} long tooltips");
}
