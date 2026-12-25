//! The side Changed: the bar of every file, the next file, the part of the review that is
//! shown, and Finish review and Hand off beside the diff.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use glintdiff_core::classify::TriageBucket;
use glintdiff_core::providers::ReviewVerdict;
use glintdiff_core::store::{DerivedStatus, ReviewComment, ReviewStatus};

use super::*;
use crate::changes_ui::{
    COMMENTS_BUTTON_KEY, GO_ON_KEY, SCOPE_BUTTON_KEY, SCOPE_MENU_KEY, SCOPE_NOTE_KEY,
};
use crate::finish_ui::{COPY_PROMPT_KEY, FORM_COMMENTS_KEY, SEND_KEY, SideForm, VERDICTS_KEY};
use crate::frame_ui::WindowTab;
use crate::review_bar::{BarColors, BarForm, BarState, Part, REVIEW_BAR_KEY, ReviewBar};
use crate::theme::GuiTheme;
use crate::{NavFilter, NavViewMode, PUBLISH_INPUT_KEY};

pub(super) fn git_in(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=Reviewer"])
        .args(["-c", "user.email=reviewer@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

pub(super) fn window_of(fx: &Fixture) -> Runtime<AppState> {
    let state = AppState::from_config(fx.config.clone(), false);
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    let mut rt = polled_window(state);
    settle(&mut rt);
    rt
}

pub(super) fn bar_of(state: &AppState) -> std::rc::Rc<ReviewBar> {
    state.review_bar_versioned().0
}

/// The parts of `bar` in the form it has at `width`.
fn bar_parts(bar: &ReviewBar, width: f32) -> Vec<Part> {
    bar.parts(width, bar.form(width, None))
}

fn bar_path(state: &AppState, at: usize) -> String {
    state.entries[bar_of(state).files[at].entry]
        .stat
        .path
        .clone()
}

/// The files the list shows, in its order.
fn listed_files(state: &AppState) -> Vec<usize> {
    let rows = state.nav_rows();
    (0..rows.len()).filter_map(|row| rows.entry(row)).collect()
}

/// Presses the middle of the part of the bar that `file` is in.
fn press_bar_at(rt: &mut Runtime<AppState>, file: usize) {
    let [x, y, w, h] = element_rect(rt, REVIEW_BAR_KEY);
    let part = bar_parts(&bar_of(&rt.state), w)
        .into_iter()
        .find(|part| part.files.contains(&file))
        .expect("every file is in a part");
    let at = (x + part.x + part.width / 2.0, y + h / 2.0);
    rt.pointer_down(at.0, at.1);
    rt.pointer_up(at.0, at.1);
    settle(rt);
}

pub(super) fn select(rt: &mut Runtime<AppState>, path: &str) {
    let path = path.to_string();
    rt.update(move |s, tx| s.open_changed_file(&path, tx));
    settle(rt);
}

fn show_whole_list(rt: &mut Runtime<AppState>) {
    rt.update(|s, _| {
        s.collapsed_buckets.clear();
        s.collapsed_dirs.clear();
        s.nav_rows_changed();
    });
    settle(rt);
}

// ----- The bar ----------------------------------------------------------------------------

/// Checks the bar against the list, and that its parts hold every file once and in order.
fn assert_bar_is_the_list(state: &AppState) {
    let bar = bar_of(state);
    let files: Vec<usize> = bar.files.iter().map(|file| file.entry).collect();
    assert_eq!(files, listed_files(state));
    assert_eq!(files.len(), state.entries.len());
    for file in &bar.files {
        let expected = match state.entries[file.entry].status {
            DerivedStatus::Reviewed => BarState::Reviewed,
            DerivedStatus::Stale => BarState::Changed,
            _ => BarState::NotReviewed,
        };
        assert_eq!(file.state, expected);
        assert!(file.listed);
    }
    for width in [160.0, 420.0, 900.0] {
        let form = bar.form(width, None);
        let parts = bar.parts(width, form);
        let held: Vec<usize> = parts.iter().flat_map(|part| part.files.clone()).collect();
        assert_eq!(held, (0..bar.files.len()).collect::<Vec<_>>(), "{width}");
        for (part, next) in parts.iter().zip(parts.iter().skip(1)) {
            assert!(
                next.x >= part.x + part.width - 0.01,
                "parts lie over each other"
            );
        }
        let last = parts.last().unwrap();
        assert!(
            (last.x + last.width - width).abs() < 0.1,
            "{width}: {last:?}"
        );
        if form == BarForm::Blocks {
            assert!(parts.iter().all(|part| part.width >= 2.0), "{width}");
        }
        for part in &parts {
            let middle = part.x + part.width / 2.0;
            let middle = bar.file_at(middle, width, form).unwrap();
            assert!(part.files.contains(&middle));
        }
    }
}

#[test]
fn the_bar_of_a_review_of_one_file_is_that_file() {
    let fx = create_fixture();
    std::fs::write(
        fx.config.repo_path.join(PRICING),
        "pub fn discount() -> i64 {\n    0\n}\n",
    )
    .unwrap();
    let mut config = fx.config.clone();
    config.target = DiffTarget::UncommittedOnly;
    let rt = polled_window(AppState::from_config(config, false));
    assert_eq!(rt.state.entries.len(), 1);
    assert_bar_is_the_list(&rt.state);
    let bar = bar_of(&rt.state);
    assert_eq!(bar_parts(&bar, 400.0).len(), 1);
    assert_eq!((bar.current, bar.next), (Some(0), None));
    assert_eq!(
        bar.spoken,
        format!(
            "1 file: 0 reviewed, 0 changed after you reviewed them, 1 not reviewed. This one: \
             {PRICING}."
        )
    );
}

#[test]
fn the_bar_of_two_thousand_files_is_the_list_in_solid_bands() {
    let fx = create_rows_fixture(1996);
    let mut rt = window_of(&fx);
    assert_eq!(rt.state.entries.len(), 2000);
    show_whole_list(&mut rt);
    assert_bar_is_the_list(&rt.state);

    let width = element_rect(&rt, REVIEW_BAR_KEY)[2];
    let bar = bar_of(&rt.state);
    assert_eq!(bar.form(width, None), BarForm::Bands);
    let parts = bar_parts(&bar, width);
    assert_eq!(parts.len(), 2000, "every file has its place");
    // One piece of colour for each group.
    assert_eq!(bar.pieces(width).len(), bar.groups.len());
    // A large change is wider than a small one.
    let width_of = |path: &str| {
        let file = (0..bar.files.len()).find(|&at| bar_path(&rt.state, at) == path);
        let part = parts
            .iter()
            .find(|part| part.files.contains(&file.unwrap()));
        part.unwrap().width / part.unwrap().files.len() as f32
    };
    assert!(width_of(WIDE) > 2.0 * width_of("gen/file_0000.txt"));

    // The bar is one element with its text, not one per file.
    let (role, name, _) = accessible(&rt, REVIEW_BAR_KEY);
    assert_eq!(
        (role.as_str(), name.as_str()),
        ("slider", "Files of the review")
    );
    assert!(bar.spoken.starts_with("2000 files: 0 reviewed, "));
    let drawn = rt.elements().len();
    assert!(drawn < 1500, "{drawn} elements for 2000 files");
    assert!(built_keys(&rt, "nav-file").len() < 100);

    // The list, the bar and the row at the end of a file agree here too.
    let next = rt.state.next_file().unwrap().path;
    assert_eq!(bar_path(&rt.state, bar.next.unwrap()), next);
    let start = rt.state.selected_path.clone().unwrap();
    press_bar_at(&mut rt, bar.next.unwrap());
    assert_eq!(rt.state.selected_path.as_deref(), Some(next.as_str()));
    select(&mut rt, &start);
    text_key(&mut rt, "]");
    assert_eq!(rt.state.selected_path.as_deref(), Some(next.as_str()));
}

#[test]
fn few_files_are_blocks_and_many_are_one_band_for_each_group() {
    // The bar is about this wide in a window of 1320 points.
    const WIDTH: f32 = 860.0;
    for (files, form) in [
        (5, BarForm::Blocks),
        (60, BarForm::Blocks),
        (224, BarForm::Bands),
    ] {
        let fx = create_rows_fixture(files - 4);
        let mut rt = window_of(&fx);
        show_whole_list(&mut rt);
        assert_eq!(rt.state.entries.len(), files);
        assert_bar_is_the_list(&rt.state);
        let bar = bar_of(&rt.state);
        assert_eq!(bar.form(WIDTH, None), form, "{files}");

        // An untouched review is one calm piece for each group, with a gap between groups only.
        let pieces = bar.pieces(WIDTH);
        assert_eq!(pieces.len(), bar.groups.len(), "{files}");
        assert!(bar.groups.len() > 1);
        for pair in pieces.windows(2) {
            let gap = pair[1].x - pair[0].x - pair[0].width;
            assert!((4.0..6.0).contains(&gap), "{files}: {gap}");
        }
        assert!(pieces.iter().all(|piece| {
            piece.state == BarState::NotReviewed && piece.listed && piece.width >= 8.0
        }));
    }
}

#[test]
fn a_band_is_coloured_where_its_reviewed_and_changed_files_are() {
    const WIDTH: f32 = 860.0;
    let mut bar = ReviewBar {
        groups: vec!["Source", "Docs"],
        files: (0..224)
            .map(|entry| crate::review_bar::BarFile {
                entry,
                weight: 10.0,
                state: BarState::NotReviewed,
                reviewed: 0.0,
                commented: false,
                listed: true,
                group: usize::from(entry >= 200),
                kind: if entry >= 200 {
                    TriageBucket::Docs
                } else {
                    TriageBucket::Source
                },
            })
            .collect(),
        ..ReviewBar::default()
    };
    for file in &mut bar.files[..50] {
        (file.state, file.reviewed) = (BarState::Reviewed, 1.0);
    }
    bar.files[20].state = BarState::Changed;
    bar.files[20].reviewed = 0.0;
    let parts = bar.parts(WIDTH, BarForm::Bands);
    let at = |file: usize| parts[file].x + parts[file].width / 2.0;
    let colour = |x: f32| {
        // The last one drawn is on top.
        let pieces = bar.pieces(WIDTH);
        let over = |p: &&crate::review_bar::Piece| x >= p.x && x < p.x + p.width;
        pieces.iter().rev().find(over).map(|p| p.state)
    };
    assert_eq!(colour(at(0)), Some(BarState::Reviewed));
    assert_eq!(colour(at(20)), Some(BarState::Changed));
    assert_eq!(colour(at(49)), Some(BarState::Reviewed));
    assert_eq!(colour(at(51)), Some(BarState::NotReviewed));
    assert_eq!(colour(at(223)), Some(BarState::NotReviewed));
    // Two of green around the amber one, the rest of the source, and the docs.
    assert_eq!(bar.pieces(WIDTH).len(), 5);
    // One file of two thousand is still seen.
    let one = |bar: &ReviewBar| {
        let pieces = bar.pieces(WIDTH);
        pieces
            .iter()
            .find(|p| p.state == BarState::Changed)
            .map(|p| p.width)
    };
    assert!(one(&bar).unwrap() >= 2.0);

    // Files the filter leaves out are quieter, and stay where they are.
    for file in &mut bar.files[..50] {
        file.listed = false;
    }
    assert_eq!(bar.parts(WIDTH, BarForm::Bands), parts);
    assert!(bar.pieces(WIDTH).iter().any(|p| !p.listed));
}

/// What is not reviewed has the colour of its group; what was done to a file wins over it.
#[test]
fn what_is_not_reviewed_has_the_colour_of_its_group() {
    const WIDTH: f32 = 860.0;
    let theme = GuiTheme::dark();
    let colors = BarColors::of_theme(&theme);
    let fx = create_rows_fixture(200);
    let mut rt = window_of(&fx);
    show_whole_list(&mut rt);
    let kinds = |s: &AppState| -> Vec<TriageBucket> {
        let bar = bar_of(s);
        let kind = |f: &crate::review_bar::BarFile| s.entries[f.entry].base_bucket;
        assert!(bar.files.iter().all(|file| file.kind == kind(file)));
        let pieces = bar.pieces(WIDTH);
        for piece in &pieces {
            let color = colors.of(piece.state, piece.kind);
            assert_eq!(color, theme.group_color(piece.kind));
        }
        pieces.iter().map(|piece| piece.kind).collect()
    };
    let by_group = kinds(&rt.state);
    assert!(by_group.len() > 1, "{by_group:?}");
    let mut each_once = by_group.clone();
    each_once.dedup();
    assert_eq!(by_group, each_once);
    // In an order without groups every file still has the colour of its kind.
    for order in [NavViewMode::DirectoryTree, NavViewMode::FlatChurn] {
        rt.update(move |s, _| s.set_list_order(order));
        show_whole_list(&mut rt);
        assert!(bar_of(&rt.state).groups.is_empty());
        let seen = kinds(&rt.state);
        assert!(by_group.iter().all(|kind| seen.contains(kind)), "{seen:?}");
    }
    // A file with a question is among the ones to look at, and still what it was.
    rt.update(|s, _| {
        s.set_list_order(NavViewMode::TriageGroups);
        s.entries[0].status = DerivedStatus::Question;
        s.entries[0].effective_bucket = TriageBucket::StaleOrFlagged;
        s.nav_rows_changed();
    });
    settle(&mut rt);
    assert_eq!(bar_of(&rt.state).groups[0], "Stale / Flagged");
    kinds(&rt.state);

    // Files joined into one block have the colour of the largest that is not reviewed.
    let mut files = bar_of(&rt.state).files[..3].to_vec();
    let kinds = [
        TriageBucket::Docs,
        TriageBucket::Source,
        TriageBucket::Tests,
    ];
    for ((file, kind), weight) in files.iter_mut().zip(kinds).zip([9.0, 5.0, 2.0]) {
        (file.kind, file.weight, file.state) = (kind, weight, BarState::NotReviewed);
    }
    assert_eq!(crate::review_bar::kind_of(&files), TriageBucket::Docs);
    files[0].state = BarState::Reviewed;
    assert_eq!(crate::review_bar::kind_of(&files), TriageBucket::Source);

    for kind in TriageBucket::ALL {
        assert_eq!(colors.of(BarState::Reviewed, kind), theme.good);
        assert_eq!(colors.of(BarState::Changed, kind), theme.warn);
    }
}

/// The name of a group has its colour beside it, in the list and on the Overview.
#[test]
fn the_name_of_a_group_has_its_colour_beside_it() {
    let fx = create_rows_fixture(3);
    let mut rt = window_of(&fx);
    show_whole_list(&mut rt);
    let theme = GuiTheme::dark();
    let marks = |rt: &Runtime<AppState>| -> Vec<rune::Color> {
        let marks = rt
            .elements()
            .into_iter()
            .filter(|e| e.key.as_deref() == Some(crate::theme::GROUP_MARK_KEY) && !e.exiting);
        marks.map(|e| e.fill).collect()
    };
    let expected: Vec<rune::Color> = TriageBucket::ALL
        .into_iter()
        .filter(|kind| rt.state.entries.iter().any(|e| e.effective_bucket == *kind))
        .map(|kind| theme.group_color(kind))
        .collect();
    assert!(expected.len() > 1);
    assert_eq!(marks(&rt), expected, "in the list");
    rt.update(|s, tx| s.show_tab(WindowTab::Overview, Some(tx)));
    settle(&mut rt);
    assert_eq!(marks(&rt), expected, "on the Overview");
}

#[test]
fn the_form_of_the_bar_does_not_flicker_while_the_window_is_resized() {
    let fx = create_rows_fixture(56);
    let mut rt = window_of(&fx);
    show_whole_list(&mut rt);
    let bar = bar_of(&rt.state);
    assert_eq!(bar.files.len(), 60);
    // Over every width and back, a point at a time and shaking on the way.
    let mut form = None;
    let mut changes = 0;
    let there = (200..1200).chain((200..1200).rev());
    for width in there {
        for shake in [0.0, 6.0, -6.0] {
            let now = bar.form(width as f32 + shake, form);
            changes += usize::from(form.is_some_and(|was| was != now));
            form = Some(now);
        }
    }
    assert_eq!(changes, 2, "to blocks once, and to bands once");
}

#[test]
fn a_press_on_a_band_opens_the_file_the_text_names() {
    let fx = create_rows_fixture(220);
    let mut rt = window_of(&fx);
    show_whole_list(&mut rt);
    let [x, y, w, h] = element_rect(&rt, REVIEW_BAR_KEY);
    let bar = bar_of(&rt.state);
    assert_eq!(bar.form(w, None), BarForm::Bands);
    for file in [3, 100, 223] {
        let part = bar_parts(&bar, w)[file].clone();
        let at = (x + part.x + part.width / 2.0, y + h / 2.0);
        rt.pointer_move(at.0, at.1);
        settle(&mut rt);
        let (_, said, _) = accessible(&rt, crate::review_bar::REVIEW_BAR_TOOLTIP_KEY);
        let path = bar_path(&rt.state, file);
        let group = bar.groups[bar.files[file].group];
        assert!(said.starts_with(&format!("{group} · {path} · +")), "{said}");
        rt.pointer_down(at.0, at.1);
        rt.pointer_up(at.0, at.1);
        settle(&mut rt);
        assert_eq!(rt.state.selected_path.as_deref(), Some(path.as_str()));
    }
}

#[test]
fn the_text_of_the_bar_lies_over_everything_and_whole_in_the_window() {
    text_of_bar_is_over_everything((1320.0, 820.0));
}

#[test]
fn the_text_of_the_bar_lies_over_everything_and_whole_in_a_narrow_window() {
    text_of_bar_is_over_everything((760.0, 600.0));
}

/// The text of the bar is over all that is beside and below it, whole and readable, at both
/// ends of the bar.
fn text_of_bar_is_over_everything(window: (f32, f32)) {
    use crate::review_bar::{REVIEW_BAR_TOOLTIP_KEY, TOOLTIP_PATH_KEY};
    let fx = create_rows_fixture(56);
    let deep = "a/folder/within/a/folder/that/goes/on/and/on/for/much/longer/than/any/window/\
                of/this/size/has/room/for/in/one/line/the_file_at_the_end.rs";
    for panel in [false, true] {
        let mut rt = window_of(&fx);
        rt.viewport = window;
        rt.update(|s, _| s.inspector_open = panel);
        show_whole_list(&mut rt);
        settle(&mut rt);
        let count = bar_of(&rt.state).files.len();
        for file in [0, count - 1] {
            let entry = bar_of(&rt.state).files[file].entry;
            let name = rt.state.entries[entry].stat.path.clone();
            for path in [name.as_str(), deep] {
                rt.update(|s, _| {
                    s.entries[entry].stat.path = path.to_string();
                    s.nav_rows_changed();
                });
                rt.pointer_move(1.0, 1.0);
                settle(&mut rt);
                let [x, y, w, h] = element_rect(&rt, REVIEW_BAR_KEY);
                // A long path can be in another place of the list.
                let bar = bar_of(&rt.state);
                let at = bar.files.iter().position(|f| f.entry == entry).unwrap();
                let part = bar_parts(&bar, w)[at].clone();
                rt.pointer_move(x + part.x + part.width / 2.0, y + h / 2.0);
                settle(&mut rt);

                let case = format!("panel {panel}, {path}");
                let elements = rt.elements();
                let tip_at = elements
                    .iter()
                    .position(|e| e.key.as_deref() == Some(REVIEW_BAR_TOOLTIP_KEY))
                    .unwrap_or_else(|| panic!("no text: {case}"));
                let tip = &elements[tip_at];
                let [left, top, wide, tall] = tip.rect;
                assert!(left >= 0.0 && left + wide <= window.0, "{case}: {tip:?}");
                assert!(top >= y + h && top <= y + h + 12.0, "{case}: {tip:?}");
                assert!(top + tall <= window.1, "{case}: {tip:?}");
                assert_eq!(tip.fill.a, 1.0, "{case}");
                assert_eq!(tip.visible, tip.rect, "cut off: {case}");
                // Nothing is drawn after it, and nothing but the window is around it.
                assert!(
                    elements[tip_at..]
                        .iter()
                        .all(|e| e.path.starts_with(&tip.path)),
                    "{case}: something is over it"
                );
                assert_eq!(tip.path.matches('/').count(), 1, "{}", tip.path);
                assert!(tip.label.as_deref().unwrap().contains(path), "{case}");

                // The name of the file is there, also when its folders are not.
                let shown = element_rect(&rt, TOOLTIP_PATH_KEY);
                assert!(shown[0] >= left && shown[0] + shown[2] <= left + wide);
                let name_len = path.rsplit('/').next().unwrap().len() as f32;
                assert!(shown[2] > name_len * 4.0, "{case}: {shown:?}");

                // The pointer goes on along the bar and is not taken by the text.
                rt.pointer_move(x + part.x + part.width / 2.0, y + h - 0.5);
                settle(&mut rt);
                assert!(rt.find(REVIEW_BAR_TOOLTIP_KEY).is_some(), "{case}");
            }
            rt.update(|s, _| {
                s.entries[entry].stat.path = name.clone();
                s.nav_rows_changed();
            });
        }
    }
}

#[test]
fn a_file_the_list_leaves_out_stays_in_the_bar_and_opens_from_it() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    select(&mut rt, PRICING);
    rt.update(|s, _| assert!(s.mark_shown_file(ReviewStatus::Reviewed)));
    rt.update(|s, _| {
        s.nav_filter = NavFilter::UnreviewedOnly;
        s.nav_rows_changed();
    });
    select(&mut rt, PRICING_TEST);
    let bar = bar_of(&rt.state);
    assert_eq!(bar.files.len(), 2);
    let hidden = (0..2).find(|&at| !bar.files[at].listed).unwrap();
    assert_eq!(bar_path(&rt.state, hidden), PRICING);
    assert_eq!(bar.files[hidden].state, BarState::Reviewed);
    press_bar_at(&mut rt, hidden);
    assert_eq!(focused_path(&rt.state), Some(PRICING));
}

#[test]
fn the_bar_names_the_file_under_the_pointer_and_goes_by_the_arrow_keys() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    let first = bar_path(&rt.state, 0);
    select(&mut rt, &first);
    let [x, y, w, h] = element_rect(&rt, REVIEW_BAR_KEY);
    let second = bar_parts(&bar_of(&rt.state), w)[1].clone();
    rt.pointer_move(x + second.x + second.width / 2.0, y + h / 2.0);
    settle(&mut rt);
    let other = bar_path(&rt.state, 1);
    let (_, said, _) = accessible(&rt, crate::review_bar::REVIEW_BAR_TOOLTIP_KEY);
    assert!(said.starts_with(&format!("Tests · {other} · +")), "{said}");
    assert!(said.ends_with(" · not reviewed · next"), "{said}");

    rt.update(|_, tx| tx.focus(REVIEW_BAR_KEY, true));
    settle(&mut rt);
    press(&mut rt, Key::Right, plain());
    assert_eq!(focused_path(&rt.state), Some(other.as_str()));
    press(&mut rt, Key::Home, plain());
    assert_eq!(
        focused_path(&rt.state),
        Some(bar_path(&rt.state, 0).as_str())
    );
}

// ----- The names in the list ----------------------------------------------------------------

/// The rows of files that are drawn: the path, the name and the folder of each.
fn file_rows(
    rt: &Runtime<AppState>,
) -> Vec<(
    rune::ElementInfo,
    rune::ElementInfo,
    Option<rune::ElementInfo>,
)> {
    let elements = rt.elements();
    let part = |row: &rune::ElementInfo, part: &str| {
        let path = format!("{}/path/{part}", row.path);
        elements.iter().find(|e| e.path == path).cloned()
    };
    elements
        .iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("file-row-")))
        .map(|row| (row.clone(), part(row, "name").unwrap(), part(row, "folder")))
        .collect()
}

/// With few files and with many, in a wide list and in the narrowest: the name of a file is
/// there first and whole, its folder gives way, and what was cut is still said.
#[test]
fn a_row_of_the_list_has_the_whole_name_of_its_file_first() {
    for files in [1, 56, 220] {
        let fx = create_rows_fixture(files);
        let mut rt = window_of(&fx);
        let deep = "crates/a_crate/src/with/folders/in/folders/of/folders/and/more/of/them";
        rt.update(|s, _| {
            // Deep folders, a name of its own length for each file, and one at the top.
            for (at, entry) in s.entries.iter_mut().enumerate() {
                let name = format!("file_{at}_{}.rs", "x".repeat(at % 12));
                entry.stat.path = match at {
                    0 => name,
                    _ => format!("{deep}/{name}"),
                };
            }
            s.nav_mode = NavViewMode::FlatPath;
        });
        show_whole_list(&mut rt);
        assert_eq!(rt.state.entries.len(), files + 4);
        for width in [220.0, 320.0, 700.0] {
            rt.update(move |s, _| s.nav_width = width);
            settle(&mut rt);
            let rows = file_rows(&rt);
            assert!(rows.len() >= (files + 4).min(15), "{}", rows.len());
            for (row, name, folder) in rows {
                let path = row.key.as_deref().unwrap().strip_prefix("file-row-");
                let path = path.unwrap();
                let case = format!("{width}: {path}");
                let (_, file) = path.rsplit_once('/').unwrap_or(("", path));
                assert_eq!(name.text.as_deref(), Some(file), "{case}");
                // Cut only where the row has no room for more of it, the folder gone first.
                let room = folder.as_ref().map_or(0.0, |folder| folder.rect[2]);
                assert!(!name.text_cut || room < 1.0, "the name is cut: {case}");
                assert!(!name.text_cut || width < 300.0, "{case}");
                // Under the pointer only what cannot be read in the row.
                let cut = folder.as_ref().is_some_and(|folder| folder.text_cut);
                assert_eq!(help_as_read(&row).as_deref(), cut.then_some(path), "{case}");
                // Read out in one piece, however much of it is drawn.
                let said = row.accessible_name.as_deref().unwrap();
                assert_eq!(said.matches(path).count(), 1, "{said}");
                let Some(folder) = folder else {
                    assert_eq!(path, file);
                    continue;
                };
                assert_eq!(folder.text.as_deref(), Some(deep), "{case}");
                assert_eq!(folder.text_cut, width < 700.0, "{case}");
                assert!(folder.rect[0] >= name.rect[0] + name.rect[2], "{case}");
                assert_ne!(folder.text_color, name.text_color, "{case}");
            }
        }
    }
}

/// The text under the pointer without the invisible places where a long one may break.
fn help_as_read(row: &rune::ElementInfo) -> Option<String> {
    let help = row.help.as_deref()?;
    Some(help.replace(crate::tooltips::MAY_END, ""))
}

/// A name that is longer than the list is cut at its end, and only then.
#[test]
fn a_name_longer_than_the_list_is_cut_and_said_whole() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    let long = format!("src/{}.rs", "long_name_".repeat(12));
    let path = long.clone();
    rt.update(move |s, _| s.entries[0].stat.path = path);
    show_whole_list(&mut rt);
    let rows = file_rows(&rt);
    let row = |path: &str| {
        let key = format!("file-row-{path}");
        let row = rows.iter().find(|r| r.0.key.as_deref() == Some(&key));
        row.unwrap_or_else(|| panic!("no row for {path}"))
    };
    let (whole, name, _) = row(&long);
    assert!(name.text_cut);
    assert!(name.rect[0] + name.rect[2] <= whole.rect[0] + whole.rect[2]);
    assert_eq!(help_as_read(whole).as_deref(), Some(long.as_str()));
    assert!(
        rows.iter()
            .filter(|r| r.0.key != whole.key)
            .all(|r| !r.1.text_cut)
    );
}

// ----- The next file ----------------------------------------------------------------------

/// From every file, the bar, `]` and the row at its end lead to the same one, with the files
/// marked on the way, until nothing is left.
#[test]
fn the_bar_the_key_and_the_last_row_agree_on_the_next_file() {
    let fx = create_rows_fixture(5);
    let mut rt = window_of(&fx);
    show_whole_list(&mut rt);
    let total = rt.state.entries.len();
    // Not from the first file: the way goes round the end of the list.
    let start = bar_path(&rt.state, 3);
    select(&mut rt, &start);
    let mut seen = Vec::new();
    loop {
        let here = rt.state.selected_path.clone().unwrap();
        seen.push(here.clone());
        let bar = bar_of(&rt.state);
        assert_eq!(bar_path(&rt.state, bar.current.unwrap()), here);
        let next = rt.state.next_file().filter(|next| next.to_review);
        let Some(next) = next else {
            break;
        };

        text_key(&mut rt, "]");
        assert_eq!(rt.state.selected_path.as_deref(), Some(next.path.as_str()));
        select(&mut rt, &here);
        press_bar_at(&mut rt, bar.next.unwrap());
        assert_eq!(rt.state.selected_path.as_deref(), Some(next.path.as_str()));
        select(&mut rt, &here);

        rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
        press(&mut rt, Key::Text("G".into()), plain());
        assert_eq!(text_of_key(&rt, "next-file-path"), next.path);
        click_shown(&mut rt, GO_ON_KEY);
        assert_eq!(rt.state.selected_path.as_deref(), Some(next.path.as_str()));
        assert_eq!(status_of(&rt.state, &here), DerivedStatus::Reviewed);
        rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
        settle(&mut rt);
    }
    assert_eq!(seen.len(), total, "every file once: {seen:?}");

    // The last one is marked by the same button, which then finishes the review.
    rt.update(|s, tx| s.mark_reviewed_and_go_on(tx));
    settle(&mut rt);
    assert_eq!(rt.state.summary.reviewed_files, total);
    assert_eq!(rt.state.go_on(), crate::changes_ui::GoOn::Done);
    rt.update(|s, tx| s.mark_reviewed_and_go_on(tx));
    settle(&mut rt);
    assert_eq!(rt.state.side_form(), Some(SideForm::HandOff));
}

#[test]
fn files_the_filter_hides_are_said_to_be_left_at_the_end() {
    let fx = create_rows_fixture(3);
    let mut rt = window_of(&fx);
    // The generated files are in a closed group, as the list starts.
    let hidden = rt.state.entries.len() - listed_files(&rt.state).len();
    assert_eq!(hidden, 0, "the fixture has no closed group");
    rt.update(|s, _| {
        for bucket in s
            .entries
            .iter()
            .map(|e| e.effective_bucket)
            .collect::<Vec<_>>()
        {
            s.collapsed_buckets.insert(bucket);
        }
        let shown = s.entries.iter().find(|e| e.stat.path == LONG).unwrap();
        let bucket = shown.effective_bucket;
        s.collapsed_buckets.remove(&bucket);
        s.nav_rows_changed();
    });
    for path in [LONG, WIDE, HUNKS, BUNDLE] {
        select(&mut rt, path);
        rt.update(|s, _| {
            s.mark_shown_file(ReviewStatus::Reviewed);
            s.reload_shown_file();
        });
        settle(&mut rt);
    }
    let left = rt.state.entries.len() - 4;
    assert_eq!(rt.state.go_on(), crate::changes_ui::GoOn::Hidden(left));
    rt.update(|s, tx| s.mark_reviewed_and_go_on(tx));
    settle(&mut rt);
    assert_eq!(listed_files(&rt.state).len(), rt.state.entries.len());
}

// ----- The file: its hunks ----------------------------------------------------

#[test]
fn the_box_of_a_hunk_marks_it_and_fills_the_bar() {
    let fx = create_rows_fixture(0);
    let mut rt = window_of(&fx);
    select(&mut rt, HUNKS);
    let (role, name, states) = accessible(&rt, "hunk-toggle-0");
    assert_eq!(
        (role.as_str(), name.as_str()),
        ("check-box", "Hunk 1 reviewed")
    );
    assert!(!states.iter().any(|state| state == "checked"), "{states:?}");
    click(&mut rt, "hunk-toggle-0");
    settle(&mut rt);
    let (_, _, states) = accessible(&rt, "hunk-toggle-0");
    assert!(states.iter().any(|state| state == "checked"), "{states:?}");
    let bar = bar_of(&rt.state);
    let here = &bar.files[bar.current.unwrap()];
    assert_eq!(here.state, BarState::NotReviewed);
    assert!(here.reviewed > 0.0 && here.reviewed < 1.0);
    click(&mut rt, "hunk-toggle-0");
    settle(&mut rt);
    let bar = bar_of(&rt.state);
    assert_eq!(bar.files[bar.current.unwrap()].reviewed, 0.0);
}

// ----- The part that is shown -------------------------------------------------------------

/// A pull request of this machine, with a second working tree where its author goes on.
pub(super) struct Author {
    pub(super) tree: PathBuf,
    head_ref: String,
}

impl Author {
    fn of(fx: &Fixture) -> (Self, DiffTarget) {
        let key = fetch_pull_request_locally(fx);
        let tree = fx.config.repo_path.parent().unwrap().join("author");
        git_in(
            &fx.config.repo_path,
            &[
                "worktree",
                "add",
                tree.to_str().unwrap(),
                "feat/safe-discount",
            ],
        );
        let author = Self {
            tree,
            head_ref: key.head_ref(),
        };
        (author, key.target())
    }

    /// Commits what `file` says now, on top of the last commit or in place of it, and lets
    /// the review's copy of the pull request see it.
    pub(super) fn push(&self, file: &str, text: &str, amend: bool) {
        std::fs::write(self.tree.join(file), text).unwrap();
        git_in(&self.tree, &["add", "."]);
        if amend {
            git_in(&self.tree, &["commit", "--amend", "-m", "rewritten"]);
        } else {
            git_in(&self.tree, &["commit", "-m", "address the review"]);
        }
        git_in(&self.tree, &["update-ref", &self.head_ref, "HEAD"]);
    }
}

pub(super) fn pull_request_window(fx: &Fixture) -> (Runtime<AppState>, Author) {
    let (author, target) = Author::of(fx);
    let mut config = fx.config.clone();
    config.target = target;
    let mut rt = polled_window(AppState::from_config(config, false));
    settle(&mut rt);
    assert_eq!(entry_paths(&rt.state).len(), 2);
    (rt, author)
}

/// Picks the part named `label` in the list `m` opens, by the keyboard.
pub(super) fn choose_part(rt: &mut Runtime<AppState>, label: &str) {
    text_key(rt, "m");
    assert!(rt.find(SCOPE_MENU_KEY).is_some());
    let at = rt.state.scopes().iter().position(|s| s.label == label);
    let at = at.unwrap_or_else(|| panic!("no part {label}"));
    press(rt, Key::Home, plain());
    for _ in 0..at {
        press(rt, Key::Down, plain());
    }
    press(rt, Key::Enter, plain());
    settle(rt);
    assert!(rt.state.changes.scope.is_none());
    assert_eq!(
        accessible(rt, SCOPE_BUTTON_KEY).1,
        format!("Shown: {label}")
    );
}

pub(super) fn scope_note_text(rt: &Runtime<AppState>) -> Option<String> {
    let ws = rt.state.workspace.as_ref()?;
    let words = glintdiff_core::review_scope::scope_note(
        &rt.state.config.target,
        &ws.context,
        &rt.state.summary,
    );
    assert_eq!(words.is_some(), rt.find(SCOPE_NOTE_KEY).is_some());
    words
}

fn review_everything(rt: &mut Runtime<AppState>) {
    for path in entry_paths(&rt.state) {
        select(rt, &path);
        rt.update(|s, _| assert!(s.mark_shown_file(ReviewStatus::Reviewed)));
        settle(rt);
    }
    // The list is read once more, as after any change, and with it the head is finished.
    text_key(rt, "r");
    settle(rt);
    assert_eq!(rt.state.summary.reviewed_files, rt.state.entries.len());
}

#[test]
fn since_your_last_review_shows_what_was_pushed_after_it() {
    let fx = create_fixture();
    let (mut rt, author) = pull_request_window(&fx);
    assert_eq!(scope_note_text(&rt), None, "everything is shown");
    review_everything(&mut rt);

    author.push(PRICING_TEST, "#[test]\nfn more() {}\n", false);
    text_key(&mut rt, "r");
    settle(&mut rt);
    assert_eq!(entry_paths(&rt.state).len(), 2, "still all changes");
    assert_eq!(status_of(&rt.state, PRICING_TEST), DerivedStatus::Stale);

    choose_part(&mut rt, "Since your last review");
    assert_eq!(entry_paths(&rt.state), [PRICING_TEST]);
    let note = scope_note_text(&rt).expect("a line says that this is not all");
    assert!(note.contains("since"), "{note}");
    assert_bar_is_the_list(&rt.state);

    // A mark there is one of the whole file, so it holds in all changes too.
    rt.update(|s, _| assert!(s.mark_shown_file(ReviewStatus::Reviewed)));
    click(&mut rt, "scope-show-all");
    settle(&mut rt);
    assert_eq!(entry_paths(&rt.state).len(), 2);
    assert_eq!(status_of(&rt.state, PRICING_TEST), DerivedStatus::Reviewed);
    assert_eq!(scope_note_text(&rt), None);
}

#[test]
fn since_your_last_review_works_after_a_force_push_and_says_when_it_cannot() {
    let fx = create_fixture();
    let (mut rt, author) = pull_request_window(&fx);
    review_everything(&mut rt);

    // The branch is rewritten: the commit that was reviewed is on no branch any more.
    author.push(PRICING_TEST, "#[test]\nfn rewritten() {}\n", true);
    choose_part(&mut rt, "Since your last review");
    assert_eq!(entry_paths(&rt.state), [PRICING_TEST]);
    assert_eq!(status_of(&rt.state, PRICING_TEST), DerivedStatus::Stale);

    // Once Git has thrown it away there is nothing to compare with: everything is shown, and
    // the line says why.
    git_in(
        &fx.config.repo_path,
        &["reflog", "expire", "--expire=now", "--all"],
    );
    git_in(&fx.config.repo_path, &["gc", "--prune=now", "--quiet"]);
    text_key(&mut rt, "r");
    settle(&mut rt);
    assert_eq!(
        entry_paths(&rt.state).len(),
        2,
        "{:?}",
        rt.state.status_message
    );
    let note = scope_note_text(&rt).expect("a line says why everything is shown");
    assert!(note.contains("ll changes"), "{note}");
}

#[test]
fn one_commit_of_a_pull_request_takes_no_marks() {
    let fx = create_fixture();
    let (mut rt, author) = pull_request_window(&fx);
    author.push(PRICING_TEST, "#[test]\nfn more() {}\n", false);
    text_key(&mut rt, "r");
    settle(&mut rt);
    choose_part(&mut rt, "feat: clamp discount percentage");
    assert_eq!(entry_paths(&rt.state).len(), 2);
    let before = rt.state.summary.reviewed_files;
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    text_key(&mut rt, "v");
    assert_eq!(rt.state.summary.reviewed_files, before);
    assert!(rt.state.status_message.is_some(), "it says why");
    // Nor a comment on a line that is not the newest one's.
    rt.update(|s, _| s.status_message = None);
    text_key(&mut rt, "c");
    assert!(!rt.state.composer_open);
    assert!(rt.state.status_message.is_some(), "it says why");
}

#[test]
fn the_parts_of_a_branch_are_its_modes_and_escape_changes_nothing() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    let labels: Vec<String> = rt.state.scopes().into_iter().map(|s| s.label).collect();
    assert_eq!(
        labels,
        [
            "All changes",
            "Since your last review",
            "Uncommitted",
            "Committed",
            "feat: clamp discount percentage"
        ]
    );
    click(&mut rt, SCOPE_BUTTON_KEY);
    settle(&mut rt);
    assert!(rt.find(SCOPE_MENU_KEY).is_some());
    press(&mut rt, Key::Down, plain());
    press(&mut rt, Key::Escape, plain());
    assert!(rt.find(SCOPE_MENU_KEY).is_none());
    assert_eq!(rt.state.config.target, DiffTarget::BranchAndWorkingTree);

    choose_part(&mut rt, "Committed");
    assert_eq!(rt.state.config.target, DiffTarget::CommittedOnly);
    assert!(scope_note_text(&rt).is_some());
}

// ----- Finish review ----------------------------------------------------------------------

/// A host that keeps every review it is given: a GitHub MCP server on this machine.
pub(super) struct Host {
    url: String,
    reviews: Arc<Mutex<Vec<serde_json::Value>>>,
}

impl Host {
    pub(super) fn start() -> Self {
        use serde_json::{Value, json};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let reviews = Arc::new(Mutex::new(Vec::new()));
        let kept = reviews.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let Some(body) = read_request(&mut stream) else {
                    continue;
                };
                let request: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                let method = request["method"].as_str().unwrap_or_default();
                let result = match method {
                    "initialize" => json!({
                        "protocolVersion": "2025-03-26",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "host" }
                    }),
                    "tools/list" => {
                        json!({ "tools": [{ "name": "create_pull_request_review" }] })
                    }
                    "tools/call" => {
                        kept.lock().unwrap().push(request["params"].clone());
                        let url = "https://github.com/acme/repo/pull/55#pullrequestreview-1";
                        let text = json!({ "html_url": url }).to_string();
                        json!({ "content": [{ "type": "text", "text": text }] })
                    }
                    _ => json!({}),
                };
                let answer = match request.get("id") {
                    Some(id) => json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string(),
                    None => String::new(),
                };
                let status = if answer.is_empty() {
                    "202 Accepted"
                } else {
                    "200 OK"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: \
                     {}\r\nConnection: close\r\n\r\n{answer}",
                    answer.len()
                );
            }
        });
        Self { url, reviews }
    }

    pub(super) fn reviews(&self) -> Vec<serde_json::Value> {
        self.reviews.lock().unwrap().clone()
    }

    /// Makes this the host of the repository of `state`.
    fn serve(&self, state: &mut AppState) {
        use glintdiff_core::config::{GitHubBackend, McpServerConfig};
        state.app_config.github.backend = GitHubBackend::Mcp;
        state.app_config.mcp_servers.insert(
            "github".into(),
            McpServerConfig::StreamableHttp {
                url: self.url.clone(),
                bearer_token_env: None,
                headers: Default::default(),
            },
        );
    }
}

/// The body of one HTTP request, whole.
fn read_request(stream: &mut std::net::TcpStream) -> Option<String> {
    let mut raw = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let n = stream.read(&mut buffer).ok().filter(|n| *n > 0)?;
        raw.extend_from_slice(&buffer[..n]);
        let text = String::from_utf8_lossy(&raw).to_string();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let length = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, n)| n.trim().parse::<usize>().ok())
            .unwrap_or(0);
        if body.len() >= length {
            return Some(body.to_string());
        }
    }
}

pub(super) fn add_comment(
    state: &AppState,
    path: &str,
    line: Option<u32>,
    label: &str,
    body: &str,
) -> i64 {
    let ws = state.workspace.as_ref().unwrap();
    ws.store
        .add_comment(&NewComment {
            session_id: ws.session.id,
            path: Some(path.into()),
            anchor_kind: if line.is_some() {
                AnchorKind::Line
            } else {
                AnchorKind::File
            },
            side: DiffSide::New,
            start_line: line,
            end_line: line,
            hunk_hash: None,
            label: label.into(),
            blocking: label == "blocker",
            body: body.into(),
            snippet: None,
        })
        .unwrap()
        .id
}

/// A window on a pull request with comments of every kind: two that go out on a line, one
/// that goes out in the summary, a resolved one and one that is on the host already.
pub(super) fn finish_window(fx: &Fixture, host: Option<&Host>) -> Runtime<AppState> {
    let mut rt = polled_window(finish_state(fx, host));
    settle(&mut rt);
    rt
}

pub(super) fn finish_state(fx: &Fixture, host: Option<&Host>) -> AppState {
    git_in(
        &fx.config.repo_path,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/repo.git",
        ],
    );
    let mut state = AppState::from_config(fx.config.clone(), false);
    if let Some(host) = host {
        host.serve(&mut state);
    }
    add_comment(&state, PRICING, Some(2), "comment", "Name it percent.");
    add_comment(&state, PRICING, Some(3), "question", "Can this overflow?");
    add_comment(&state, PRICING_TEST, None, "nit", "One more case, please.");
    let resolved = add_comment(&state, PRICING, Some(1), "comment", "Settled long ago.");
    add_comment(&state, PRICING, Some(1), "comment", "Said before.");
    let ws = state.workspace.as_ref().unwrap();
    ws.store.resolve_comment_by_human(resolved).unwrap();
    let stored = ws.store.list_comments(ws.session.id, None).unwrap();
    let said: Vec<_> = stored
        .iter()
        .filter(|c| c.body == "Said before.")
        .map(glintdiff_core::store::PublishedComment::from)
        .collect();
    ws.store
        .mark_comments_published(&said, "https://github.com/acme/repo/pull/55#r1")
        .unwrap();
    state.refresh_entries();
    state.settle();
    let ws = state.workspace.as_ref().unwrap();
    ws.store
        .upsert_pr_cache(ws.session.id, &sample_pull_request())
        .unwrap();
    let context = ws
        .load_cached_external_context(&Default::default())
        .unwrap();
    state.set_external(context);
    state
}

pub(super) fn form_bodies(state: &AppState) -> Vec<String> {
    let body = |at: usize| state.all_comments[at].body.clone();
    let form = state.side_form().expect("a form is open");
    state.form_comments(form).into_iter().map(body).collect()
}

/// Presses the form's button and waits for the host's answer.
pub(super) fn press_send(rt: &mut Runtime<AppState>) {
    click(rt, SEND_KEY);
    settle(rt);
    rt.update(|s, _| s.settle());
    settle(rt);
}

const GOES: [&str; 3] = [
    "Name it percent.",
    "Can this overflow?",
    "One more case, please.",
];

#[test]
fn the_host_gets_exactly_the_comments_that_are_listed_and_only_by_the_button() {
    let fx = create_fixture();
    let host = Host::start();
    let mut rt = finish_window(&fx, Some(&host));

    text_key(&mut rt, "P");
    assert_eq!(rt.state.side_form(), Some(SideForm::Finish));
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(form_bodies(&rt.state), GOES);
    // They are on screen, and the ones that do not go are not.
    let drawn = drawn_text(&rt);
    for body in GOES {
        assert!(drawn.contains(body), "{body} is not listed");
    }
    let (_, list) = drawn.split_once("Goes with it: 3 comments").unwrap();
    assert!(!list.contains("Settled long ago.") && !list.contains("Said before."));
    assert!(list.contains("1 on no line of the diff"), "{list}");
    assert!(
        list.contains("1 open comment is on GitHub already"),
        "{list}"
    );

    // Neither typing, Enter, a verdict nor closing sends anything.
    assert!(field_has_focus(&rt, PUBLISH_INPUT_KEY));
    press(&mut rt, Key::Text("Nearly there".into()), plain());
    press(&mut rt, Key::Enter, plain());
    assert_eq!(rt.state.publish_summary.text, "Nearly there\n");
    press(&mut rt, Key::Enter, command());
    click(&mut rt, "verdict-approve");
    settle(&mut rt);
    press(&mut rt, Key::Escape, plain());
    assert_eq!(rt.state.side_form(), None);
    assert_eq!(rt.state.outstanding_requests(), 0);
    assert!(host.reviews().is_empty());

    // The form comes back as it was left, and its button sends what it lists.
    text_key(&mut rt, "P");
    assert_eq!(rt.state.publish_verdict(), ReviewVerdict::Approve);
    press_send(&mut rt);
    let reviews = host.reviews();
    assert_eq!(reviews.len(), 1, "{:?}", rt.state.status_message);
    let sent = &reviews[0]["arguments"];
    assert_eq!(sent["event"], "APPROVE");
    let lines: Vec<(u64, &str)> = sent["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["line"].as_u64().unwrap(), c["body"].as_str().unwrap()))
        .collect();
    assert_eq!(
        lines,
        [(2, "Name it percent."), (3, "question: Can this overflow?")]
    );
    assert_eq!(
        sent["body"],
        format!(
            "Nearly there\n\n### Review Notes\n- `{PRICING_TEST}`: nit: One more case, please."
        )
    );
    // What went out is not offered again, and the form starts empty.
    text_key(&mut rt, "P");
    assert_eq!(form_bodies(&rt.state), [""; 0]);
    assert_eq!(rt.state.publish_summary.text, "");
}

#[test]
fn nothing_is_sent_when_the_comments_have_changed_under_the_form() {
    let fx = create_fixture();
    let host = Host::start();
    let mut rt = finish_window(&fx, Some(&host));
    text_key(&mut rt, "P");
    // Another program, on the same database.
    add_comment(&rt.state, PRICING, Some(4), "blocker", "Not seen yet.");
    press_send(&mut rt);
    assert!(host.reviews().is_empty());
    let said = rt.state.status_message.clone().unwrap();
    assert!(
        said.starts_with("Nothing was sent: the comments have changed"),
        "{said}"
    );
    // The new one is listed now, and the verdict follows it.
    assert_eq!(rt.state.side_form(), Some(SideForm::Finish));
    assert_eq!(form_bodies(&rt.state).len(), 4);
    assert_eq!(rt.state.publish_verdict(), ReviewVerdict::RequestChanges);
    press_send(&mut rt);
    assert_eq!(host.reviews().len(), 1);
    assert_eq!(host.reviews()[0]["arguments"]["event"], "REQUEST_CHANGES");
}

#[test]
fn an_empty_review_is_not_sent_without_a_verdict() {
    let fx = create_fixture();
    let host = Host::start();
    let mut rt = finish_window(&fx, Some(&host));
    let goes = rt.state.form_comments(SideForm::Finish);
    let ids: Vec<i64> = goes
        .iter()
        .map(|&at| rt.state.all_comments[at].id)
        .collect();
    rt.update(|s, _| {
        for id in ids {
            s.resolve_comment(id);
        }
        s.settle();
    });
    text_key(&mut rt, "P");
    assert_eq!(rt.state.publish_verdict(), ReviewVerdict::Comment);
    press_send(&mut rt);
    assert!(host.reviews().is_empty());
    assert_eq!(rt.state.side_form(), Some(SideForm::Finish));
    let said = rt.state.status_message.clone().unwrap();
    assert!(said.starts_with("There is nothing to send yet"), "{said}");
}

#[test]
fn a_blocking_comment_starts_the_verdict_at_request_changes_and_warns_on_approve() {
    let fx = create_fixture();
    let mut rt = finish_window(&fx, None);
    text_key(&mut rt, "P");
    assert_eq!(rt.state.publish_verdict(), ReviewVerdict::Comment);
    // Approve says what is left to look at.
    let (_, approve, _) = accessible(&rt, "verdict-approve");
    assert_eq!(approve, "Approve. 2 files are not reviewed.");

    add_comment(&rt.state, PRICING, Some(4), "blocker", "This panics.");
    rt.update(|s, _| {
        s.refresh_entries();
        s.settle();
    });
    settle(&mut rt);
    assert_eq!(rt.state.publish_verdict(), ReviewVerdict::RequestChanges);
    let (_, approve, _) = accessible(&rt, "verdict-approve");
    assert_eq!(approve, "Approve. 1 of your comments blocks.");

    // Once the reviewer has picked, their choice stays.
    rt.update(|_, tx| tx.focus(VERDICTS_KEY, true));
    settle(&mut rt);
    press(&mut rt, Key::Up, plain());
    assert_eq!(rt.state.publish_verdict(), ReviewVerdict::Approve);
    let (_, _, states) = accessible(&rt, "verdict-approve");
    assert!(states.iter().any(|state| state == "checked"), "{states:?}");
}

#[test]
fn finish_review_says_what_is_left_and_leads_there() {
    let fx = create_fixture();
    let mut rt = finish_window(&fx, None);
    rt.update(|s, _| {
        let ws = s.workspace.as_ref().unwrap();
        let draft = NewComment {
            session_id: ws.session.id,
            path: Some(PRICING.into()),
            anchor_kind: AnchorKind::File,
            side: DiffSide::New,
            start_line: None,
            end_line: None,
            hunk_hash: None,
            label: "comment".into(),
            blocking: false,
            body: "Pin this.".into(),
            snippet: None,
        };
        ws.store.add_comment_proposal(&draft, "assistant").unwrap();
        let proposals = ws.store.list_comment_proposals(ws.session.id, true);
        s.set_suggestions(proposals.unwrap());
    });
    text_key(&mut rt, "P");
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("2 of 2 files not reviewed"), "{drawn}");
    assert!(drawn.contains("1 suggestion of the assistant not looked at. Nothing of it is sent."));
    let next = rt.state.next_file().unwrap().path;
    click(&mut rt, "finish-go-on");
    settle(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(next.as_str()));
    assert_eq!(
        rt.state.side_form(),
        Some(SideForm::Finish),
        "the form stays"
    );

    click_shown(&mut rt, "finish-suggestions");
    assert_eq!(rt.state.side_form(), None);
    assert!(rt.state.shows_panel_tab(crate::InspectorTab::Assistant));
}

/// A form takes the panel's place and leaves the panel as it was, which is a setting too:
/// closing it must not count as a change of Settings.
#[test]
fn a_form_leaves_the_panel_open_or_closed_as_it_was() {
    let fx = create_fixture();
    let mut rt = finish_window(&fx, None);
    rt.update(|s, _| s.theme_spec = s.app_config.ui.theme.clone());
    for open in [false, true] {
        for hand_off in [false, true] {
            rt.update(|s, _| {
                s.inspector_open = open;
                s.app_config.ui.inspector_open = open;
                if hand_off {
                    s.open_hand_off();
                } else {
                    s.open_publish_modal();
                }
            });
            settle(&mut rt);
            assert!(rt.state.panel_shown(), "open: {open}");
            click(&mut rt, "panel-close");
            settle(&mut rt);
            assert_eq!(rt.state.side_form(), None);
            assert_eq!(rt.state.panel_shown(), open);
            assert_eq!(rt.state.focused_pane() == FocusPane::Inspector, open);
            let before = rt.state.app_config.clone();
            rt.update(|s, _| s.open_settings());
            settle(&mut rt);
            rt.update(|s, _| s.close_settings());
            settle(&mut rt);
            assert_eq!(rt.state.app_config, before, "open: {open}");
            assert_eq!(rt.state.inspector_open, open);
        }
    }

    // Hiding the panel hides the form in its place too.
    rt.update(|s, _| {
        s.open_hand_off();
        s.toggle_side_panel();
    });
    settle(&mut rt);
    assert!(!rt.state.panel_shown());
    assert_eq!(rt.state.side_form(), None);
}

#[test]
fn tab_goes_through_the_parts_of_the_form_and_a_comment_shows_its_line() {
    let fx = create_fixture();
    let mut rt = finish_window(&fx, None);
    text_key(&mut rt, "P");
    for part in [VERDICTS_KEY, FORM_COMMENTS_KEY, SEND_KEY] {
        press(&mut rt, Key::Tab, plain());
        assert!(field_has_focus(&rt, part), "Tab does not reach {part}");
    }
    press(&mut rt, Key::Tab, shift());
    assert!(field_has_focus(&rt, FORM_COMMENTS_KEY));
    press(&mut rt, Key::Down, plain());
    press(&mut rt, Key::Enter, plain());
    assert_eq!(rt.state.cursor_line(), Some((DiffSide::New, 3)));
    assert_eq!(
        rt.state.side_form(),
        Some(SideForm::Finish),
        "the form stays"
    );
}

// ----- Hand off ---------------------------------------------------------------------------

#[test]
fn hand_off_copies_the_open_comments_and_saves_nothing_in_the_repository() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    add_comment(&rt.state, PRICING, Some(2), "comment", "Name it percent.");
    let done = add_comment(&rt.state, PRICING, Some(3), "comment", "Settled long ago.");
    rt.update(|s, _| {
        s.refresh_entries();
        s.settle();
        s.resolve_comment(done);
        s.settle();
    });
    assert_eq!(
        accessible(&rt, crate::frame_ui::PRIMARY_ACTION_KEY).1,
        "Hand off"
    );
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    text_key(&mut rt, "P");
    assert_eq!(rt.state.side_form(), Some(SideForm::HandOff));
    assert_eq!(form_bodies(&rt.state), ["Name it percent."]);
    click(&mut rt, COPY_PROMPT_KEY);
    settle(&mut rt);
    let copied = clipboard.text().expect("the prompt is copied").to_string();
    assert!(copied.contains("Name it percent.") && copied.contains(PRICING));
    assert!(!copied.contains("Settled long ago."));

    // A file of the repository is never written, by its own path or through a link.
    let repo = &fx.config.repo_path;
    let outside = repo.parent().unwrap().join("out");
    std::fs::create_dir_all(&outside).unwrap();
    let mut refused = vec![
        repo.join("review.md"),
        repo.join(".git/review.md"),
        repo.join(PRICING),
        outside.join("../repo/review.md"),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(repo.join(PRICING), outside.join("link.md")).unwrap();
        std::os::unix::fs::symlink(repo.join("new.md"), outside.join("dangling.md")).unwrap();
        refused.extend([outside.join("link.md"), outside.join("dangling.md")]);
    }
    // Nor one of its other worktrees, whichever of them is open.
    let other = repo.parent().unwrap().join("other");
    let folder = other.to_str().unwrap();
    git_in(repo, &["worktree", "add", "-q", "--detach", folder, "HEAD"]);
    refused.extend([other.join("review.md"), other.join(PRICING)]);
    let before = std::fs::read_to_string(repo.join(PRICING)).unwrap();
    for path in &refused {
        rt.update(|s, _| s.save_export(path.clone(), "words".into()));
        settle(&mut rt);
        let said = rt.state.status_message.clone().unwrap();
        assert!(
            said.starts_with("Not saved: "),
            "{}: {said}",
            path.display()
        );
    }
    assert_eq!(std::fs::read_to_string(repo.join(PRICING)).unwrap(), before);
    assert!(!repo.join("review.md").exists() && !repo.join("new.md").exists());
    assert!(!other.join("review.md").exists());
    let saved = outside.join("review.md");
    rt.update(|s, _| s.save_export(saved.clone(), "words".into()));
    settle(&mut rt);
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "words");
}

// ----- The panel --------------------------------------------------------------------------

#[test]
fn a_long_list_of_comments_builds_the_cards_in_view() {
    let fx = create_fixture();
    let mut rt = window_of(&fx);
    for n in 0..400 {
        add_comment(
            &rt.state,
            PRICING,
            Some(1 + n % 4),
            "comment",
            &format!("Remark {n}."),
        );
    }
    rt.update(|s, _| {
        s.refresh_entries();
        s.settle();
    });
    settle(&mut rt);
    click(&mut rt, COMMENTS_BUTTON_KEY);
    settle(&mut rt);
    let cards = |rt: &Runtime<AppState>| {
        let all: Vec<&ReviewComment> = rt.state.all_comments.iter().collect();
        all.into_iter()
            .filter(|c| {
                rt.find(&crate::comments_ui::comment_card_key(c.id))
                    .is_some()
            })
            .map(|c| c.id)
            .collect::<Vec<_>>()
    };
    let first = cards(&rt);
    assert!(
        !first.is_empty() && first.len() < 40,
        "{} cards",
        first.len()
    );
    // The wheel goes through them.
    let [x, y, w, h] = element_rect(&rt, crate::focus_ui::SIDE_PANEL_SCROLL_KEY);
    for _ in 0..10 {
        rt.wheel(x + w / 2.0, y + h / 2.0, -200.0);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    let further = cards(&rt);
    assert!(
        further.len() < 40 && further.iter().all(|id| !first.contains(id)),
        "{further:?} after {first:?}"
    );
    // The last one is brought in by its key, and so is its place in the panel.
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    settle(&mut rt);
    text_key(&mut rt, "G");
    let last = rt.state.all_comments.last().unwrap().id;
    let shown = cards(&rt);
    assert!(shown.contains(&last) && shown.len() < 40);

    // The list of Finish review is as long, and as cheap.
    rt.update(|s, _| {
        s.set_external(glintdiff_core::providers::ExternalReviewContext {
            pull_request: Some(sample_pull_request()),
            ..Default::default()
        });
    });
    text_key(&mut rt, "P");
    assert_eq!(rt.state.form_comments(SideForm::Finish).len(), 400);
    let rows = built_keys(&rt, "form-comment-card-").len();
    assert!(rows > 0 && rows < 60, "{rows} rows");
}

#[test]
fn a_narrow_window_cuts_nothing_of_the_forms_off() {
    let fx = create_fixture();
    let state = finish_state(&fx, None);
    let mut rt = Runtime::new(state, view, (760.0, 820.0), Env::new(true, 2.0));
    rt.on_key = Some(handle_key);
    rt.poll = Some(crate::poll_state);
    settle(&mut rt);
    text_key(&mut rt, "P");
    let inside = |rt: &Runtime<AppState>, keys: &[&str]| {
        for key in keys {
            let [x, y, w, h] = element_rect(rt, key);
            assert!(
                x >= 0.0 && x + w <= 760.5 && y >= 0.0 && y + h <= 820.5,
                "{key} is cut off: {x} {y} {w} {h}"
            );
        }
    };
    inside(
        &rt,
        &[
            REVIEW_BAR_KEY,
            PUBLISH_INPUT_KEY,
            VERDICTS_KEY,
            SEND_KEY,
            "panel-close",
            COMMENTS_BUTTON_KEY,
        ],
    );
    assert!(element_rect(&rt, REVIEW_BAR_KEY)[2] >= 160.0);
    text_key(&mut rt, "m");
    press(&mut rt, Key::Escape, plain());
    rt.update(|s, _| s.toggle_scope_menu());
    settle(&mut rt);
    inside(&rt, &["scope-rows"]);
}

/// The palette and the text of the bar say of a submodule what its row in the list says.
#[test]
fn the_palette_and_the_bar_show_the_commits_of_a_submodule_and_no_counts() {
    let fx = create_submodule_fixture();
    let mut rt = window_of(&fx);
    let (old, new) = (&POINTER_1[..7], &POINTER_2[..7]);
    let hints = rt.state.filtered_palette_entries();
    let hint = |path: &str| {
        let entry = hints.iter().find(|entry| entry.label == path);
        entry.expect(path).hint.clone().unwrap()
    };
    assert_eq!(hint("src/lib.rs"), "M +1 -1");
    assert_eq!(hint("tool"), format!("D +0 -2 +{old}"));

    let [x, y, w, h] = element_rect(&rt, REVIEW_BAR_KEY);
    let bar = bar_of(&rt.state);
    for (path, commits) in [
        ("vendor/dep", format!("{old}..{new}")),
        ("vendor/gone", format!("-{old}")),
        ("vendor/new", format!("+{new}")),
    ] {
        assert_eq!(hint(path), format!("S {commits}"));
        let mut files = 0..bar.files.len();
        let at = files.find(|&at| bar_path(&rt.state, at) == path).unwrap();
        let part = bar_parts(&bar, w)[at].clone();
        rt.pointer_move(x + part.x + part.width / 2.0, y + h / 2.0);
        settle(&mut rt);
        let (_, said, _) = accessible(&rt, crate::review_bar::REVIEW_BAR_TOOLTIP_KEY);
        let expected = format!("{path} · {commits} · not reviewed");
        assert!(said.contains(&expected), "{said}");
    }
}
