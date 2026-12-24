//! Preview cards on Home: on the rows of the list, and on the links of the details.

use std::sync::{Arc, Mutex};

use glintdiff_core::link_preview::DWELL;
use rune::Key;

use super::home::{home_with_long_rows, take_calls};
use super::*;
use crate::filter_ui::FILTER_LIST_KEY;
use crate::home_ui::{HOME_ROWS_KEY, home_row_key};
use crate::link_card_ui::LINK_CARD_KEY;

/// Home with sixty pull requests, the first of them chosen.
struct Page {
    rt: Runtime<AppState>,
    calls: Arc<Mutex<Vec<String>>>,
    _home: tempfile::TempDir,
    _fx: Fixture,
}

impl Page {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = home_with_long_rows(home.path(), &fx, &calls);
        rt.update(|s, _| s.show_review_queue());
        frames(&mut rt);
        take_calls(&calls);
        Self {
            rt,
            calls,
            _home: home,
            _fx: fx,
        }
    }

    fn row(&self, index: usize) -> [f32; 4] {
        let key = home_row_key(&self.rt.state.queue.rows()[index].row.item.key);
        rect_of_key(&self.rt, &key)
    }

    fn label(&self, index: usize) -> String {
        let key = &self.rt.state.queue.rows()[index].row.item.key;
        format!("Pull request · {}#{}", key.repo_path, key.number)
    }

    /// Moves the pointer onto the row at `index`, `dx` points from its left.
    fn point_at(&mut self, index: usize, dx: f32) {
        let [x, y, _, h] = self.row(index);
        self.rt.pointer_move(x + dx, y + h / 2.0);
        frames(&mut self.rt);
    }

    fn rest(&mut self) {
        std::thread::sleep(DWELL + std::time::Duration::from_millis(20));
        frames(&mut self.rt);
    }

    fn card(&self) -> Option<String> {
        self.rt
            .find(LINK_CARD_KEY)
            .map(|_| text_of_key(&self.rt, "link-card-heading"))
    }
}

#[test]
fn a_row_shows_the_card_of_its_pull_request_once_the_pointer_rests_on_it_and_asks_nobody() {
    let mut page = Page::new();
    // The pointer crosses rows on its way: none of them shows a card.
    for index in 1..6 {
        page.point_at(index, 40.0);
        assert_eq!(page.card(), None, "row {index}");
    }
    page.rest();
    assert_eq!(page.card(), Some(page.label(5)));
    assert!(page.rt.state.link_card.fetches.is_empty());
    assert!(take_calls(&page.calls).is_empty(), "no host is asked");

    // The card is beside the row, whole in the window, and the row still takes the press.
    let card = rect_of_key(&page.rt, LINK_CARD_KEY);
    let row = page.row(5);
    assert!(card[1] >= row[1] + row[3] || card[1] + card[3] <= row[1]);
    assert!(card[0] >= 0.0 && card[0] + card[2] <= page.rt.viewport.0);

    // On the next row the wait starts over.
    page.point_at(6, 40.0);
    assert_eq!(page.card(), None);
    page.rest();
    assert_eq!(page.card(), Some(page.label(6)));
    page.rt.pointer_leave();
    frames(&mut page.rt);
    assert_eq!(page.card(), None);
}

#[test]
fn the_chosen_row_has_no_card_while_its_details_are_beside_it() {
    let mut page = Page::new();
    assert_eq!(page.rt.state.home.cursor, 0);
    page.point_at(0, 40.0);
    page.rest();
    assert_eq!(page.card(), None);

    // A press chooses the row under the pointer, and takes its card down with that.
    page.point_at(3, 40.0);
    page.rest();
    assert!(page.card().is_some());
    let [x, y, _, h] = page.row(3);
    page.rt.pointer_down(x + 40.0, y + h / 2.0);
    page.rt.pointer_up(x + 40.0, y + h / 2.0);
    frames(&mut page.rt);
    assert_eq!(page.rt.state.home.cursor, 3);
    assert_eq!(page.card(), None);
    page.point_at(3, 60.0);
    page.rest();
    assert_eq!(page.card(), None);

    // In a narrow window the details are not beside the rows.
    page.rt.viewport.0 = 556.0;
    page.rt.pointer_leave();
    frames(&mut page.rt);
    page.point_at(3, 40.0);
    page.rest();
    assert_eq!(page.card(), Some(page.label(3)));
}

#[test]
fn escape_a_key_and_scrolling_take_the_card_of_a_row_down_until_the_pointer_leaves_it() {
    let mut page = Page::new();
    for key in [Key::Escape, Key::Text("j".into())] {
        page.point_at(4, 40.0);
        page.rest();
        assert!(page.card().is_some(), "{key:?}");
        window_key(&mut page.rt, key.clone(), plain());
        frames(&mut page.rt);
        assert_eq!(page.card(), None, "{key:?}");
        assert!(page.rt.state.shows_home(), "{key:?} did nothing else");
        // The pointer trembles on the same row: the card stays away.
        page.point_at(4, 43.0);
        page.rest();
        assert_eq!(page.card(), None, "{key:?}");
        // `Esc` with no card up does what it did before.
        page.point_at(5, 40.0);
        frames(&mut page.rt);
    }

    page.point_at(4, 40.0);
    page.rest();
    assert!(page.card().is_some());
    let [x, y, _, h] = page.row(4);
    page.rt.wheel(x + 40.0, y + h / 2.0, -9.0);
    frames(&mut page.rt);
    assert_eq!(page.card(), None);
    // The rows went on under the pointer, which did not move.
    let rows = rect_of_key(&page.rt, HOME_ROWS_KEY);
    page.rt.wheel(x + 40.0, rows[1] + rows[3] / 2.0, -300.0);
    frames(&mut page.rt);
    page.rest();
    assert_eq!(page.card(), None);
}

/// The rows change under a pointer that does not move: the card was about the row that is gone
/// from there, and is gone with the frame that draws the others.
#[test]
fn rows_that_are_put_in_another_order_take_the_card_down() {
    let mut page = Page::new();
    page.point_at(5, 40.0);
    page.rest();
    let label = page.label(5);
    assert_eq!(page.card(), Some(label.clone()));
    let oldest_first = |s: &mut AppState, _: &mut rune::Tx| {
        s.queue.shown.reverse();
        s.queue.revision += 1;
    };
    page.rt.update(oldest_first);
    assert_ne!(page.label(5), label);
    page.rt.frame(1.0 / 60.0);
    assert_eq!(page.card(), None);
}

/// A dialog that opens by itself, with no key and no press that takes the card down.
#[test]
fn a_dialog_that_opens_over_the_rows_takes_the_card_down() {
    let mut page = Page::new();
    page.point_at(5, 40.0);
    page.rest();
    assert!(page.card().is_some());
    page.rt.update(|s, _| s.open_about_modal());
    page.rt.frame(1.0 / 60.0);
    assert_eq!(page.card(), None);
    page.rest();
    assert_eq!(page.card(), None);
}

#[test]
fn no_card_lies_over_the_list_of_what_can_be_typed() {
    let mut page = Page::new();
    window_key(&mut page.rt, Key::Text("f".into()), plain());
    frames(&mut page.rt);
    let list = rect_of_key(&page.rt, FILTER_LIST_KEY);
    // A row the list does not cover, though the card over it would lie on the list.
    let index = (1..20)
        .find(|&index| page.row(index)[1] > list[1] + list[3])
        .unwrap();
    page.point_at(index, 40.0);
    page.rest();
    assert!(page.rt.find(FILTER_LIST_KEY).is_some());
    assert_eq!(page.card(), None);

    // Nor does one stay when the list opens.
    window_key(&mut page.rt, Key::Escape, plain());
    frames(&mut page.rt);
    assert!(page.rt.find(FILTER_LIST_KEY).is_none());
    page.point_at(index + 1, 40.0);
    page.rest();
    assert!(page.card().is_some());
    page.rt.update(|s, _| s.queue.help.typed());
    page.rt.frame(1.0 / 60.0);
    assert!(page.rt.find(FILTER_LIST_KEY).is_some());
    assert_eq!(page.card(), None);
}

#[test]
fn a_link_to_the_pull_request_whose_details_show_has_no_card_and_other_links_do() {
    let mut page = Page::new();
    let key = page.rt.state.queue.rows()[0].row.item.key.clone();
    let url = |number: u64| format!("https://github.com/{}/pull/{number}", key.repo_path);
    page.rt.update(|s, tx| {
        s.hover_link(Some(&url(key.number)), None, tx);
        assert!(!s.link_card_hovered());
        s.hover_link(Some(&url(key.number - 1)), None, tx);
        assert!(s.link_card_hovered());
    });
    // Another row is chosen: now it is that one's link that says nothing new.
    page.rt.update(|s, tx| {
        s.select_home_row(1);
        s.hover_link(Some(&url(key.number - 1)), None, tx);
        assert!(!s.link_card_hovered());
        s.hover_link(Some(&url(key.number)), None, tx);
        assert!(s.link_card_hovered());
    });
}
