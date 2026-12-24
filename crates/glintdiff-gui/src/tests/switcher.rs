//! The switcher: what it lists, how it is filtered and walked, and what each kind of row opens.

use super::*;
use crate::strip_ui::OpenKind;
use crate::switcher_ui::{
    SWITCHER_KEY, SWITCHER_SCRIM_KEY, SWITCHER_SCROLL_KEY, SwitcherRow, TYPED_ROW_KEY,
    switcher_item_key,
};

/// A repository with a linked worktree on `feat/linked` and a branch nobody has checked out.
fn switcher_fixture() -> Fixture {
    let fx = create_worktree_fixture();
    let out = Command::new("git")
        .args(["branch", "feat/idle", "HEAD"])
        .current_dir(&fx.config.repo_path)
        .output()
        .expect("git");
    assert!(out.status.success());
    fx
}

fn open(rt: &mut Runtime<AppState>) {
    press(rt, Key::Text("l".into()), command());
    settle(rt);
    assert!(rt.state.open_pr.open);
}

fn write(rt: &mut Runtime<AppState>, words: &str) {
    type_keys(rt, words);
    settle(rt);
    assert_eq!(rt.state.open_pr.input.text, words);
}

fn title(s: &AppState) -> String {
    s.open_title().expect("something is open").name
}

#[test]
fn it_lists_what_is_open_then_worktrees_then_branches_that_are_not_checked_out() {
    let fx = switcher_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    open(&mut rt);
    let item = rt.state.open_items.active().unwrap();
    let rows = rt.state.switcher_rows();
    assert_eq!(
        *rows,
        [
            SwitcherRow::Heading("OPEN"),
            SwitcherRow::Item(item),
            SwitcherRow::Heading("WORKTREES"),
            SwitcherRow::Worktree("main".into()),
            SwitcherRow::Worktree("linked:linked".into()),
            SwitcherRow::Heading("BRANCHES"),
            SwitcherRow::Branch("refs/heads/feat/idle".into()),
            SwitcherRow::Branch("refs/heads/main".into()),
        ]
    );
    // It is a dialog with a field, and the row that `Enter` opens is marked.
    assert_eq!(accessible(&rt, SWITCHER_KEY).0, "dialog");
    assert_eq!(
        rt.state.switcher_choice(),
        Some(SwitcherRow::Worktree("linked:linked".into())),
        "what is on screen is not what one switches to"
    );
    let (role, name, states) = accessible(&rt, "worktree-row-linked:linked");
    assert_eq!(role, "button");
    assert!(name.contains("feat/linked"), "{name}");
    assert_eq!(states, ["checked"]);
    // `⌘L` closes it as well.
    press(&mut rt, Key::Text("l".into()), command());
    settle(&mut rt);
    assert!(!rt.state.open_pr.open);
}

#[test]
fn typing_filters_the_list_and_the_arrows_walk_what_is_left() {
    let fx = switcher_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    open(&mut rt);
    write(&mut rt, "FEAT/");
    let idle = SwitcherRow::Branch("refs/heads/feat/idle".into());
    assert_eq!(
        rt.state
            .switcher_rows()
            .iter()
            .filter(|r| r.opens())
            .count(),
        4
    );
    press(&mut rt, Key::Down, plain());
    assert_eq!(rt.state.switcher_choice(), Some(idle.clone()));
    // After the last row comes the line below the list, and typing on lets go of the choice.
    press(&mut rt, Key::Down, plain());
    assert_eq!(rt.state.switcher_choice(), Some(SwitcherRow::OpenFolder));
    press(&mut rt, Key::Up, plain());
    assert_eq!(rt.state.switcher_choice(), Some(idle.clone()));
    press(&mut rt, Key::Up, plain());
    assert_eq!(
        rt.state.switcher_choice(),
        Some(SwitcherRow::Worktree("linked:linked".into()))
    );
    type_keys(&mut rt, "idle");
    settle(&mut rt);
    assert_eq!(rt.state.switcher.picked, None);
    assert_eq!(rt.state.switcher_choice(), Some(idle));

    // `Enter` compares the branch with the base: a review of its own, next to the first one.
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(!rt.state.open_pr.open);
    assert_eq!(rt.state.open_items.items().len(), 2);
    assert_eq!(rt.state.open_title().unwrap().kind, OpenKind::Comparison);
    let DiffTarget::Range { head, .. } = &rt.state.config.target else {
        panic!("{:?}", rt.state.config.target);
    };
    assert!(head.contains("feat/idle"), "{head}");
}

#[test]
fn an_open_item_and_its_worktree_lead_to_the_same_item() {
    let fx = switcher_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    let first = title(&rt.state);
    open(&mut rt);
    click(&mut rt, "worktree-row-linked:linked");
    settle(&mut rt);
    assert_eq!(title(&rt.state), "feat/linked");
    assert_eq!(rt.state.open_items.items().len(), 2);

    // The main worktree is open already: its row goes back to that item.
    open(&mut rt);
    click(&mut rt, "worktree-row-main");
    settle(&mut rt);
    assert_eq!(title(&rt.state), first);
    assert_eq!(rt.state.open_items.items().len(), 2);

    // So does the item's own row, and **Close** takes the other one away without leaving.
    open(&mut rt);
    let linked = rt.state.open_items.items()[1].id;
    click(&mut rt, &format!("switcher-close-{linked}"));
    settle(&mut rt);
    assert!(rt.state.open_pr.open);
    assert_eq!(rt.state.open_items.items().len(), 1);
    assert!(rt.find(&switcher_item_key(linked)).is_none());
    assert_eq!(title(&rt.state), first);
}

#[test]
fn what_cannot_be_opened_says_why_and_the_list_stays() {
    let fx = switcher_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    open(&mut rt);
    click(&mut rt, "worktree-row-main");
    settle(&mut rt);
    let error = text_of_key(&rt, "open-pr-error");
    assert!(error.ends_with("is the worktree already open."), "{error}");
    assert!(rt.state.open_pr.open);

    // Nothing is called that, and it is no pull request.
    write(&mut rt, "no such thing");
    assert!(rt.find("open-pr-error").is_none(), "typing takes it down");
    assert!(rt.state.switcher_rows().is_empty());
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    let error = text_of_key(&rt, "open-pr-error");
    assert!(error.contains("is not a pull request"), "{error}");
}

#[test]
fn a_number_opens_that_pull_request_with_its_steps_in_the_list_s_place() {
    let fx = switcher_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_pr.starter = offline_opening;
    let mut rt = polled_window(state);
    open(&mut rt);
    write(&mut rt, "#412");
    assert_eq!(accessible(&rt, TYPED_ROW_KEY).2, ["checked"]);
    // Shown before the fetch answers: the host cannot be reached here.
    rt.poll = None;
    press(&mut rt, Key::Enter, plain());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.open_pr.fetching.as_deref(), Some("#412"));
    assert!(rt.find("open-pr-fetching").is_some());
    assert!(rt.find(SWITCHER_SCROLL_KEY).is_none());
    // `Esc` stops it, and what was on screen is what is open.
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(!rt.state.open_pr.open && rt.state.open_pr.fetching.is_none());
    assert_eq!(rt.state.open_items.items().len(), 1);
}

#[test]
fn every_way_to_the_switcher_opens_it_with_nothing_typed_but_the_hash_key() {
    let fx = create_fixture();
    let key = fetch_pull_request_locally(&fx);
    let mut rt = polled_window(AppState::from_config(
        GuiConfig {
            target: key.target(),
            ..fx.config.clone()
        },
        false,
    ));
    for control in ["btn-open-more", crate::frame_ui::NAME_BUTTON_KEY] {
        click(&mut rt, control);
        settle(&mut rt);
        assert!(rt.state.open_pr.open, "{control}");
        assert_eq!(rt.state.open_pr.input.text, "", "{control}");
        // A press beside the card closes it.
        let scrim = element_rect(&rt, SWITCHER_SCRIM_KEY);
        rt.pointer_down(scrim[0] + 4.0, scrim[1] + scrim[3] - 4.0);
        rt.pointer_up(scrim[0] + 4.0, scrim[1] + scrim[3] - 4.0);
        settle(&mut rt);
        assert!(!rt.state.open_pr.open, "{control}");
    }
    text_key(&mut rt, "#");
    settle(&mut rt);
    assert!(rt.state.open_pr.open);
    let typed = rt.state.open_pr.input.text.clone();
    assert!(typed.ends_with('7'), "the pull request on screen: {typed}");
    press(&mut rt, Key::Escape, plain());
    open(&mut rt);
    assert_eq!(rt.state.open_pr.input.text, "");

    // Behind another dialog `⌘L` does nothing, like the palette's key.
    press(&mut rt, Key::Escape, plain());
    rt.update(|s, _| s.open_about_modal());
    settle(&mut rt);
    press(&mut rt, Key::Text("l".into()), command());
    assert!(!rt.state.open_pr.open);
}

#[test]
fn a_long_list_builds_the_rows_in_view_and_keeps_the_chosen_one_there() {
    let fx = create_fixture();
    let repo = &fx.config.repo_path;
    let head = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let mut packed = String::from("# pack-refs with: peeled fully-peeled sorted\n");
    for i in 0..600 {
        packed.push_str(&format!("{} refs/heads/idle/{i:04}\n", head.trim()));
    }
    std::fs::write(repo.join(".git/packed-refs"), packed).unwrap();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    open(&mut rt);
    let rows = rt.state.switcher_rows().len();
    assert!(rows > 400, "{rows}");
    let built = built_keys(&rt, "switcher-branch-").len();
    assert!(built < 60, "{built} of {rows} rows are built");
    for _ in 0..40 {
        press(&mut rt, Key::Down, plain());
    }
    settle(&mut rt);
    let chosen = rt.state.switcher_choice().unwrap().key();
    let (list, row) = (
        element_rect(&rt, SWITCHER_SCROLL_KEY),
        element_rect(&rt, &chosen),
    );
    assert!(
        row[1] >= list[1] - 0.5 && row[1] + row[3] <= list[1] + list[3] + 0.5,
        "{row:?} in {list:?}"
    );
}
