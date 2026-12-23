//! The file as it is now beside an older version of it: which line of now a jump means, what the
//! search does when the files change, what the assistant is told, and Code Mode at work while an
//! older version shows.

use glintdiff_core::assistant::code_mode::AssistantMode;
use glintdiff_core::refs::{BROWSE_AI_NOTE, VERSION_AI_NOTE};

use super::code::*;
use super::open_items::reading;
use super::*;
use crate::frame_ui::WindowTab;
use crate::preview::SOURCE_SCROLL_KEY;
use crate::search_ui::SEARCH_STATUS_KEY;

/// Changes the parser on disk, as an editor beside the app does.
fn edit(fx: &Fixture, change: impl FnOnce(&mut Vec<String>)) {
    let path = fx.config.repo_path.join(PARSER);
    let text = std::fs::read_to_string(&path).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    change(&mut lines);
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
}

fn more_at_the_top(lines: &mut Vec<String>) {
    lines.splice(0..0, (1..=7).map(|i| format!("// Written outside {i}")));
}

/// The line of `LINE_<constant>` in the file on disk.
fn line_on_disk(fx: &Fixture, constant: u32) -> u32 {
    let text = std::fs::read_to_string(fx.config.repo_path.join(PARSER)).unwrap();
    let name = format!("const LINE_{constant}:");
    text.lines().position(|line| line.contains(&name)).unwrap() as u32 + 1
}

/// The history above the file and `steps` versions back.
fn versions_back(rt: &mut Runtime<AppState>, steps: usize) {
    text_key(rt, "H");
    settle(rt);
    for _ in 0..steps {
        text_key(rt, "<");
        settle(rt);
    }
    shows(rt, steps - 1);
}

fn is_now_on(rt: &Runtime<AppState>, constant: u32, when: &str) {
    assert!(rt.state.source_rev.is_none(), "{when}");
    assert!(!rt.state.reads_old_version(), "{when}");
    assert_eq!(rt.state.shown_path(), Some(PARSER), "{when}");
    is_on(rt, constant, when);
}

/// An answer of the assistant that cites `line` of the parser, in the side panel.
fn cite(rt: &mut Runtime<AppState>, line: u32) {
    use glintdiff_core::assistant::AssistantEvent;
    rt.update(move |s, _| {
        s.inspector_open = true;
        s.inspector_tab = InspectorTab::Assistant;
        s.assistant
            .apply(&AssistantEvent::TextDelta(format!("See {PARSER}:{line}.")));
        s.assistant.finish(None);
    });
    settle(rt);
}

#[test]
fn a_citation_goes_to_the_line_of_the_file_as_it_is_now() {
    let fx = versions_fixture();
    // The first version back has the path of now, the third one another.
    for steps in [1, 3] {
        for late in [false, true] {
            let when = format!("{steps} back, late: {late}");
            let mut rt = code_on(&fx, 250);
            cite(&mut rt, line_on_disk(&fx, 120));
            if late {
                text_key(&mut rt, "H");
                settle(&mut rt);
                rt.update(|s, _| s.hold_answers());
                for _ in 0..steps {
                    text_key(&mut rt, "<");
                }
                assert!(rt.state.source_rev.is_none() && rt.state.reads_old_version());
            } else {
                versions_back(&mut rt, steps);
            }
            click(&mut rt, "assistant-cite-0");
            deliver(&mut rt);
            is_now_on(&rt, 120, &when);
            assert_eq!(rt.state.tab(), WindowTab::Code, "{when}");

            press(&mut rt, Key::Text("o".into()), ctrl());
            deliver(&mut rt);
            is_on(&rt, 250, &format!("one step back, {when}"));
            assert_eq!(rt.state.reads_old_version(), !late, "{when}");
        }
    }
}

#[test]
fn a_citation_is_of_the_review_also_while_a_commit_is_browsed() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    cite(&mut rt, line_on_disk(&fx, 120));
    versions_back(&mut rt, 1);
    text_key(&mut rt, "g");
    text_key(&mut rt, "O");
    settle(&mut rt);
    assert!(rt.state.is_read_only_browse());
    is_on(&rt, 250, "browsing");

    click(&mut rt, "assistant-cite-0");
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Changes);
    assert_eq!(rt.state.shown_path(), Some(PARSER));
    is_on(&rt, 120, "in Changes");
    press(&mut rt, Key::Text("o".into()), ctrl());
    settle(&mut rt);
    assert_eq!(rt.state.tab(), WindowTab::Code);
    assert!(
        rt.state.is_read_only_browse(),
        "the commit is still browsed"
    );
    is_on(&rt, 250, "one step back");
}

#[test]
fn changes_shows_a_file_the_review_leaves_alone_as_it_is_now() {
    const BASE: &str = "src/base.rs";
    let fx = super::history::history_fixture(3, 2);
    let now = std::fs::read_to_string(fx.config.repo_path.join(BASE)).unwrap();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    for browse in [false, true] {
        text_key(&mut rt, "3");
        settle(&mut rt);
        rt.update(|s, _| s.open_repo_file(BASE, true));
        settle(&mut rt);
        if !rt.state.file_time_open() {
            text_key(&mut rt, "H");
        }
        for _ in 0..2 {
            text_key(&mut rt, "<");
            settle(&mut rt);
        }
        if browse {
            text_key(&mut rt, "g");
            text_key(&mut rt, "O");
            settle(&mut rt);
            assert!(rt.state.is_read_only_browse());
        }
        let text = |s: &AppState| s.source_view.as_ref().unwrap().blob.text.clone();
        assert_ne!(text(&rt.state), now);
        text_key(&mut rt, "\\");
        settle(&mut rt);
        assert_eq!(rt.state.tab(), WindowTab::Changes, "browsed: {browse}");
        assert_eq!(rt.state.shown_path(), Some(BASE));
        assert_eq!(text(&rt.state), now, "browsed: {browse}");
    }
}

#[test]
fn a_step_back_to_a_line_of_now_calls_off_a_version_on_its_way() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    let to = line_on_disk(&fx, 30);
    rt.update(move |s, tx| {
        s.navigate_to_target(PARSER.into(), to, DiffSide::New, true, Some(tx));
    });
    settle(&mut rt);
    text_key(&mut rt, "H");
    settle(&mut rt);
    for (key, constant) in [("o", 250), ("i", 30)] {
        rt.update(|s, _| s.hold_answers());
        text_key(&mut rt, "<");
        assert!(rt.state.reads_old_version());
        press(&mut rt, Key::Text(key.into()), ctrl());
        deliver(&mut rt);
        is_now_on(&rt, constant, key);
    }
}

// ----- Back to now after the file changed outside ------------------------------------------

#[test]
fn back_to_now_is_the_same_line_after_an_edit_outside() {
    let fx = versions_fixture();
    let parser = fx.config.repo_path.join(PARSER);
    let as_it_was = std::fs::read_to_string(&parser).unwrap();
    for back in [">", "H", "Esc", "tabs"] {
        std::fs::write(&parser, &as_it_was).unwrap();
        let mut rt = code_on(&fx, 250);
        let [x, y] = rect_center(element_rect(&rt, SOURCE_SCROLL_KEY));
        rt.wheel(x, y, -200.0);
        settle(&mut rt);
        // The row at the top, counted from the cursor's line, and how far it is scrolled past.
        let top = |rt: &Runtime<AppState>| {
            let (_, line) = rt.state.cursor_line().unwrap();
            let (row, into) = reading(rt).2.expect("a row at the top");
            let row: u32 = row.strip_prefix("source-line-").unwrap().parse().unwrap();
            (line - row, into)
        };
        let before = top(&rt);
        versions_back(&mut rt, 1);
        edit(&fx, more_at_the_top);
        match back {
            "Esc" => press(&mut rt, Key::Escape, plain()),
            "tabs" => {
                text_key(&mut rt, "2");
                settle(&mut rt);
                text_key(&mut rt, "3");
                settle(&mut rt);
                shows(&rt, 0);
                text_key(&mut rt, ">");
            }
            key => text_key(&mut rt, key),
        }
        settle(&mut rt);
        is_now_on(&rt, 250, back);
        assert_eq!(top(&rt), before, "{back}: scrolled as it was");
    }
}

#[test]
fn a_version_after_an_edit_outside_opens_on_the_line_that_was_read() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    versions_back(&mut rt, 1);
    edit(&fx, more_at_the_top);
    for version in 1..4 {
        text_key(&mut rt, "<");
        settle(&mut rt);
        shows(&rt, version);
        is_on(&rt, 250, "further back");
    }
}

// ----- The search and files that change ----------------------------------------------------

fn found(s: &AppState) -> Vec<(String, u32, String)> {
    let results = &s.search.as_ref().expect("a search").results;
    let results = results.iter();
    results
        .map(|m| (m.path.clone(), m.line, m.line_text.trim().to_string()))
        .collect()
}

/// Every match says what the file on disk has at its line.
fn matches_are_of_disk(fx: &Fixture, rt: &Runtime<AppState>, when: &str) {
    let found = found(&rt.state);
    assert!(!found.is_empty(), "{when}");
    for (path, line, text) in found {
        let file = std::fs::read_to_string(fx.config.repo_path.join(&path)).unwrap();
        let on_disk = file.lines().nth(line as usize - 1).map(str::trim);
        assert_eq!(on_disk, Some(text.as_str()), "{when}: {path}:{line}");
    }
}

#[test]
fn a_reread_finds_the_matches_again_and_keeps_the_one_the_reader_is_on() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    search(&mut rt, "LINE_25");
    press(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    for _ in 0..3 {
        text_key(&mut rt, "j");
        settle(&mut rt);
    }
    let on = line_text(&rt.state);
    let (path, before) = selected(&rt.state);
    assert_eq!(path, PARSER);

    edit(&fx, more_at_the_top);
    text_key(&mut rt, "r");
    settle(&mut rt);
    wait_until_found(&mut rt);
    matches_are_of_disk(&fx, &rt, "after r");
    assert_eq!(selected(&rt.state), (PARSER.to_string(), before + 7));
    // The walk goes on from there.
    text_key(&mut rt, "k");
    settle(&mut rt);
    text_key(&mut rt, "j");
    settle(&mut rt);
    assert_eq!(line_text(&rt.state), on);
}

#[test]
fn the_same_query_can_be_asked_again() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    search(&mut rt, "LINE_250");
    let first = rt.state.search.as_ref().unwrap().seq;
    edit(&fx, more_at_the_top);
    press(&mut rt, Key::Tab, plain());
    text_key(&mut rt, "g");
    text_key(&mut rt, "/");
    settle(&mut rt);
    press(&mut rt, Key::Enter, plain());
    wait_until_found(&mut rt);
    assert!(rt.state.search.as_ref().unwrap().seq > first, "asked again");
    matches_are_of_disk(&fx, &rt, "asked again");
    assert!(field_has_focus(&rt, crate::SEARCH_INPUT_KEY));

    // Once it was asked, `Enter` opens the match, as it says.
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    assert_eq!(rt.state.shown_path(), Some(selected(&rt.state).0.as_str()));

    // And so it does for a reader who has gone to a match since the field was opened.
    let asked = rt.state.search.as_ref().unwrap().seq;
    text_key(&mut rt, "g");
    text_key(&mut rt, "/");
    settle(&mut rt);
    press(&mut rt, Key::Down, plain());
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.search.as_ref().unwrap().seq, asked);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
}

#[test]
fn a_definition_names_its_file_in_a_narrow_list() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    text_key(&mut rt, "g");
    text_key(&mut rt, "r");
    wait_until_found(&mut rt);
    let long = "crates/a-crate-with-a-long-name/src/a_module/of_many/parser.rs";
    rt.update(move |s, _| {
        s.nav_width = 220.0;
        let search = s.search.as_mut().unwrap();
        search.running = true;
        let seq = search.seq;
        s.apply_search_event(seq, found_in(vec![long], true));
        s.apply_search_event(seq, finished(false));
    });
    settle(&mut rt);
    let elements = rt.elements().into_iter();
    let row = elements
        .filter(|e| e.path.contains("search-rows") && !e.exiting)
        .filter_map(|e| e.text)
        .collect::<Vec<_>>();
    assert!(
        row.iter().any(|text| text.starts_with("parser.rs")),
        "the name comes first: {row:?}"
    );
}

// ----- The assistant -----------------------------------------------------------------------

#[test]
fn the_assistant_is_told_the_line_of_now_and_the_reader_what_it_reads() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    rt.update(|s, _| {
        s.app_config.assistant.backend = glintdiff_core::config::AssistantBackend::ClaudeCode;
        s.inspector_open = true;
        s.inspector_tab = InspectorTab::Assistant;
    });
    let told = |s: &AppState| {
        let context = s.assistant_context();
        (context.focused_path, context.cursor)
    };
    let here = (
        Some(PARSER.to_string()),
        Some((DiffSide::New, line_on_disk(&fx, 250))),
    );
    assert_eq!(told(&rt.state), here);
    assert!(!drawn_text(&rt).contains(VERSION_AI_NOTE));

    versions_back(&mut rt, 3);
    assert_eq!(rt.state.shown_path(), Some(SCANNER));
    assert_eq!(told(&rt.state), here, "the file and line of now");
    assert!(drawn_text(&rt).contains(VERSION_AI_NOTE));
    assert!(!drawn_text(&rt).contains(BROWSE_AI_NOTE));

    // Another line of the older version: which one of now that is has not been worked out.
    go_to(&mut rt, 240);
    assert_eq!(told(&rt.state), (Some(PARSER.to_string()), None));

    // On its way there, and on its way back.
    text_key(&mut rt, ">");
    rt.update(|s, _| s.hold_answers());
    text_key(&mut rt, "H");
    assert!(told(&rt.state).0.as_deref() == Some(PARSER));
    deliver(&mut rt);
    assert_eq!(told(&rt.state).0.as_deref(), Some(PARSER));
    assert!(!drawn_text(&rt).contains(VERSION_AI_NOTE));
}

#[test]
fn the_code_menu_of_an_older_version_asks_about_the_file_of_now() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    versions_back(&mut rt, 3);
    let (_, line) = rt.state.cursor_line().unwrap();
    secondary_click_source(&mut rt, line);
    pick_from_code_menu(&mut rt, "ask-assistant");
    settle(&mut rt);
    let asked = rt.state.assistant_input.text.clone();
    let now = line_on_disk(&fx, 250);
    assert!(asked.contains(&format!("{PARSER}:{now}")), "{asked}");
    assert!(!asked.contains(SCANNER), "{asked}");

    // A line that is not known in the version of now is not named.
    rt.update(|s, _| s.assistant_input = rune::TextEdit::default());
    secondary_click_source(&mut rt, line + 1);
    pick_from_code_menu(&mut rt, "ask-assistant");
    settle(&mut rt);
    let asked = rt.state.assistant_input.text.clone();
    assert!(asked.contains(PARSER), "{asked}");
    let line = asked
        .split(&format!("{PARSER}:"))
        .nth(1)
        .unwrap_or_default();
    assert!(!line.starts_with(|c: char| c.is_ascii_digit()), "{asked}");
}

// ----- Code Mode while an older version shows ----------------------------------------------

#[test]
fn an_older_version_leaves_the_agent_at_work_and_starts_no_question() {
    let fx = versions_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = polled_window(code_mode_state(&fx, home.path()));
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file(PARSER, true));
    text_key(&mut rt, "3");
    settle(&mut rt);
    let mut turn = None;
    rt.update(|s, tx| {
        s.enter_code_mode();
        s.focus_pane(FocusPane::Diff, tx);
        s.code_assistant.begin_turn("Rename it.");
        turn = Some(
            s.assistant_runners
                .runner_mut(AssistantMode::Code)
                .hold_busy_for_tests(),
        );
        s.code_assistant.apply(&edit_request(1, true));
    });
    settle(&mut rt);
    let turn = turn.unwrap();
    versions_back(&mut rt, 2);
    assert!(rt.state.code_mode());
    assert!(!turn.is_cancelled(), "the agent goes on");

    // Its request is where it was: the card shows, and `gy` leads to it.
    let waits = |s: &AppState| s.code_assistant.waiting_permission().map(|p| p.id);
    assert_eq!(waits(&rt.state), Some(1));
    assert!(rt.find(crate::code_mode_ui::PERMISSION_CARD_KEY).is_some());
    text_key(&mut rt, "g");
    text_key(&mut rt, "y");
    settle(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Inspector);
    assert!(rt.state.takes_permission_keys());
    text_key(&mut rt, "n");
    settle(&mut rt);
    assert_eq!(waits(&rt.state), None, "answered from here");
    assert!(rt.state.code_mode() && !turn.is_cancelled());
    shows(&rt, 1);

    // It ends its turn, and the next question is for the file of now.
    drop(turn);
    settle(&mut rt);
    assert!(!rt.state.code_assistant.busy);
    rt.update(|s, _| {
        s.assistant_input = rune::TextEdit::new("And the tests?");
        s.submit_assistant_input();
    });
    settle(&mut rt);
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("another revision"), "{said}");
    assert!(!rt.state.code_assistant.busy);
    assert_eq!(rt.state.assistant_input.text, "And the tests?", "kept");
    assert!(rt.state.code_mode(), "Code Mode itself stays on");

    // Ask is left as anywhere, and Code Mode does not start from here.
    rt.update(|s, _| s.toggle_assistant_mode());
    assert!(!rt.state.code_mode());
    let mut said = String::new();
    rt.update(|s, _| {
        s.toggle_assistant_mode();
        said = s.status_message.clone().unwrap_or_default();
    });
    assert!(!rt.state.code_mode());
    assert!(said.contains("another revision"), "{said}");
}

#[test]
fn browsing_the_repository_at_a_version_still_stops_the_agent() {
    let fx = versions_fixture();
    let home = tempfile::tempdir().unwrap();
    let mut rt = polled_window(code_mode_state(&fx, home.path()));
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file(PARSER, true));
    text_key(&mut rt, "3");
    settle(&mut rt);
    let mut turn = None;
    rt.update(|s, tx| {
        s.enter_code_mode();
        s.focus_pane(FocusPane::Diff, tx);
        s.code_assistant.begin_turn("Rename it.");
        turn = Some(
            s.assistant_runners
                .runner_mut(AssistantMode::Code)
                .hold_busy_for_tests(),
        );
    });
    settle(&mut rt);
    versions_back(&mut rt, 1);
    text_key(&mut rt, "g");
    text_key(&mut rt, "O");
    settle(&mut rt);
    let turn = turn.unwrap();
    assert!(rt.state.code_mode() && !turn.is_cancelled(), "asked first");
    click(&mut rt, crate::repository_ui::SWITCH_DISCARD_KEY);
    settle(&mut rt);
    assert!(rt.state.is_read_only_browse());
    assert!(!rt.state.code_mode());
    assert!(turn.is_cancelled());
}

// ----- What is said while a commit is browsed ----------------------------------------------

#[test]
fn the_history_of_a_file_of_a_browsed_commit_says_whose_version_shows() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    versions_back(&mut rt, 3);
    text_key(&mut rt, "g");
    text_key(&mut rt, "O");
    settle(&mut rt);
    let label = rt.state.browse_ref().unwrap().label.clone();
    text_key(&mut rt, "H");
    settle(&mut rt);
    // Its history ends at the commit that is browsed.
    assert_eq!(oids(&rt.state).len(), 4);

    let is_said = |rt: &Runtime<AppState>, when: &str| {
        let drawn = drawn_text(rt);
        assert!(!drawn.contains("as it is now"), "{when}: {drawn}");
        let said = rt.state.status_message.clone().unwrap_or_default();
        assert!(!said.contains("as it is now"), "{when}: {said}");
    };
    let strip = drawn_text(&rt);
    assert!(
        strip.contains(&format!("The file as {label} has it")),
        "{strip}"
    );
    is_said(&rt, "open");
    for (keys, when) in [(vec!["g", "o"], "go"), (vec![">"], "at the end")] {
        for key in keys {
            text_key(&mut rt, key);
        }
        settle(&mut rt);
        let said = rt.state.status_message.clone().unwrap();
        assert!(said.contains(&label), "{when}: {said}");
        is_said(&rt, when);
    }
    text_key(&mut rt, "<");
    text_key(&mut rt, "<");
    settle(&mut rt);
    let back = rt.find("file-time-back").is_some();
    assert!(back && drawn_text(&rt).contains(&format!("Back to {label}")));
    is_said(&rt, "at an older version");
    text_key(&mut rt, "H");
    settle(&mut rt);
    assert!(rt.state.source_rev.is_none());
    is_said(&rt, "closed");
    is_on(&rt, 250, "closed");
}

#[test]
fn the_commits_and_the_facts_of_a_file_are_those_of_the_browsed_commit() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    rt.update(|s, _| s.show_inspector_tab(InspectorTab::FileInfo));
    settle(&mut rt);
    let known = |s: &AppState| -> Vec<String> {
        let dossier = s.file_dossier.dossier.as_ref().expect("the facts");
        let commits = dossier.commits.iter();
        commits.map(|commit| commit.subject.clone()).collect()
    };
    assert_eq!(known(&rt.state)[0], "Change one constant");
    versions_back(&mut rt, 3);
    text_key(&mut rt, "g");
    text_key(&mut rt, "O");
    settle(&mut rt);
    assert!(rt.state.is_read_only_browse());
    assert_eq!(rt.state.shown_path(), Some(SCANNER));
    assert_eq!(known(&rt.state)[0], "Drop five constants");
    text_key(&mut rt, "H");
    settle(&mut rt);
    let listed = rt.state.code.time.as_ref().unwrap();
    assert_eq!(listed.history.entries[0].subject, "Drop five constants");
}

// ----- Rules of late answers and of the list ------------------------------------------------

#[test]
fn a_match_opens_the_file_as_it_is_now_also_from_an_older_version() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    search(&mut rt, "LINE_120:");
    // The older version is read from the list's side of the window, with its matches there.
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    settle(&mut rt);
    versions_back(&mut rt, 1);
    assert!(rt.state.reads_old_version());
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    settle(&mut rt);
    press(&mut rt, Key::Down, plain());
    settle(&mut rt);
    assert_eq!(selected(&rt.state), (PARSER.into(), line_on_disk(&fx, 120)));
    is_now_on(&rt, 120, "a match");
}

#[test]
fn the_commits_of_a_file_the_reader_left_do_not_come_in_for_another() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    rt.update(|s, _| s.hold_answers());
    text_key(&mut rt, "H");
    rt.update(|s, _| s.open_repo_file(USER, true));
    while rt.state.shown_path() != Some(USER) {
        assert!(answer(&mut rt), "the file arrives");
    }
    // The commits of the first file arrived on the way, and its row is gone.
    assert!(!rt.state.file_time_open());

    // Opened, closed and opened again: only the last answer is the one of this row.
    for _ in 0..3 {
        text_key(&mut rt, "H");
    }
    assert_eq!(rt.state.file_time_path().as_deref(), Some(USER));
    assert!(answer(&mut rt));
    let time = rt.state.code.time.as_ref().unwrap();
    assert!(
        time.history.loading && time.history.is_empty(),
        "the page of the row that was closed is dropped"
    );
    deliver(&mut rt);
    let time = rt.state.code.time.as_ref().unwrap();
    assert_eq!(time.history.entries[0].subject, "Add the reader");
}

// ----- What it looks like -------------------------------------------------------------------

/// Where the text `said` starts from the left, in window points.
fn text_starts(rt: &Runtime<AppState>, said: &str) -> f32 {
    let elements = rt.elements().into_iter();
    let mut found = elements.filter(|e| !e.exiting && e.text.as_deref() == Some(said));
    let found = found.next().unwrap_or_else(|| panic!("no text {said}"));
    found.rect[0] + found.inset[0]
}

#[test]
fn the_headings_about_a_file_are_in_line_with_what_is_below_them() {
    let fx = versions_fixture();
    let mut rt = code_on(&fx, 250);
    rt.update(|s, _| s.show_inspector_tab(InspectorTab::FileInfo));
    settle(&mut rt);
    let row = text_starts(&rt, "Path");
    for heading in [
        "Outline",
        "About this file",
        "Recent commits",
        "Who knows it, by commits",
    ] {
        let at = text_starts(&rt, heading);
        assert!(
            (at - row).abs() < 0.5,
            "{heading} at {at}, its rows at {row}"
        );
    }
}

#[test]
fn the_scenes_of_the_search_show_the_list_in_a_narrow_window() {
    let fx = versions_fixture();
    for name in ["repo-search", "repo-references"] {
        let mut state = AppState::from_config(fx.config.clone(), false);
        let (_, setup) = SCENES.iter().find(|(scene, _)| *scene == name).unwrap();
        // As a picture is made: the scene is set before any frame has said how wide it is.
        setup(&mut state);
        let mut rt = Runtime::new(state, view, (760.0, 700.0), Env::new(true, 2.0));
        settle(&mut rt);
        assert!(rt.state.list_shown(), "{name}");
        assert!(rt.find(SEARCH_STATUS_KEY).is_some(), "{name}");
    }
}
