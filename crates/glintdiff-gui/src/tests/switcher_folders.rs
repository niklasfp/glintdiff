//! Another repository from the switcher: the ones opened before, a typed path and the folder
//! picker.

use super::*;
use crate::switcher_folders::{
    FOLDER_HEADING, OPEN_FOLDER_ROW_KEY, RECENT_HEADING, switcher_repository_key,
};
use crate::switcher_ui::{SWITCHER_KEY, SWITCHER_SCROLL_KEY, SwitcherRow, TYPED_ROW_KEY};

/// Some repositories, and a home folder with the list of the ones opened before.
struct Repos {
    home: tempfile::TempDir,
    folder: tempfile::TempDir,
}

impl Repos {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().unwrap(),
            folder: tempfile::tempdir().unwrap(),
        }
    }

    fn make(&self, name: &str) -> std::path::PathBuf {
        let branch = format!("fix/{}", name.replace('/', "-"));
        scratch_repository(self.folder.path(), name, &branch, APP_FILE, None)
    }

    /// A link to `repository`, on a system where everybody may make one.
    fn link_to(&self, repository: &Path) -> Option<std::path::PathBuf> {
        let link = self.folder.path().join("link");
        #[cfg(unix)]
        std::os::unix::fs::symlink(repository, &link).unwrap();
        #[cfg(not(unix))]
        let _ = repository;
        cfg!(unix).then_some(link)
    }

    /// Puts `repository` first in the list, as another window does.
    fn opened(&self, repository: &Path) {
        let paths = scratch_home_paths(self.home.path());
        let file = paths.recent_file().unwrap();
        glintdiff_core::recent::RecentRepositories::record(file, repository, chrono::Utc::now())
            .unwrap();
    }

    fn window(&self, on: &Path) -> Runtime<AppState> {
        polled_window(window_app(self.home.path(), on))
    }
}

fn open_with(rt: &mut Runtime<AppState>, control: &str) {
    click(rt, control);
    settle(rt);
    assert!(rt.state.open_pr.open, "{control}");
}

fn open(rt: &mut Runtime<AppState>) {
    press(rt, Key::Text("l".into()), command());
    settle(rt);
    assert!(rt.state.open_pr.open);
}

/// The rows under `heading`.
fn group(s: &AppState, heading: &str) -> Vec<SwitcherRow> {
    let rows = s.switcher_rows();
    let after = rows
        .iter()
        .skip_while(|row| **row != SwitcherRow::Heading(find(heading)));
    after
        .skip(1)
        .take_while(|row| !matches!(row, SwitcherRow::Heading(_)))
        .cloned()
        .collect()
}

/// The heading with the words of `heading`.
fn find(heading: &str) -> &'static str {
    [FOLDER_HEADING, RECENT_HEADING]
        .into_iter()
        .find(|known| *known == heading)
        .unwrap()
}

fn headings(s: &AppState) -> Vec<&'static str> {
    let rows = s.switcher_rows();
    let of = |row: &SwitcherRow| match row {
        SwitcherRow::Heading(title) => Some(*title),
        _ => None,
    };
    rows.iter().filter_map(of).collect()
}

fn type_path(rt: &mut Runtime<AppState>, path: &str) {
    rt.state.open_pr.input = rune::TextEdit::new(path);
    settle(rt);
}

/// The chord of **Open Repository…** on this platform.
fn open_chord() -> Mods {
    if cfg!(target_os = "macos") {
        Mods {
            logo: true,
            ..command()
        }
    } else {
        Mods {
            shift: true,
            ..command()
        }
    }
}

#[test]
fn repositories_opened_before_are_listed_newest_first_without_the_one_on_screen() {
    let repos = Repos::new();
    let names = ["one", "two", "three", "four", "five", "six", "deep/two"];
    let made: Vec<_> = names.iter().map(|name| repos.make(name)).collect();
    for repository in &made {
        repos.opened(repository);
    }
    let on = repos.make("on-screen");
    let mut rt = repos.window(&on);
    open(&mut rt);
    let row = |at: usize| SwitcherRow::Repository(made[at].clone());
    assert_eq!(
        group(&rt.state, RECENT_HEADING),
        [row(6), row(5), row(4), row(3), row(2)],
        "five, the newest first"
    );
    // What is typed finds the others too, and the folder tells two of one name apart.
    type_keys(&mut rt, "two");
    settle(&mut rt);
    assert_eq!(group(&rt.state, RECENT_HEADING), [row(6), row(1)]);
    for at in [6, 1] {
        let (role, name, _) = accessible(&rt, &switcher_repository_key(&made[at]));
        let shown = rt.state.config_paths.display(&made[at]);
        assert_eq!(
            (role.as_str(), name),
            ("button", format!("Open two, {shown}"))
        );
    }
}

#[test]
fn worktrees_of_one_repository_are_one_row_and_one_that_is_gone_is_none() {
    let fx = create_worktree_fixture();
    let repos = Repos::new();
    let main = canonical(&fx.config.repo_path);
    let mut git = Command::new("git");
    git.args(["worktree", "list", "--porcelain"]);
    let out = git.current_dir(&main).output().unwrap();
    let listed = String::from_utf8(out.stdout).unwrap();
    let mut trees = listed.lines().filter_map(|l| l.strip_prefix("worktree "));
    let linked = trees.nth(1).map(std::path::PathBuf::from).unwrap();
    let gone = repos.make("gone");
    for repository in [&gone, &main, &linked] {
        repos.opened(repository);
    }
    std::fs::rename(&gone, repos.folder.path().join("moved")).unwrap();

    let other = repos.make("other");
    let mut rt = repos.window(&other);
    open(&mut rt);
    assert_eq!(
        group(&rt.state, RECENT_HEADING),
        [SwitcherRow::Repository(linked)],
        "once, at the worktree that was opened last"
    );

    // And none at all while one of its worktrees is what is open.
    let mut rt = repos.window(&main);
    open(&mut rt);
    let rows = group(&rt.state, RECENT_HEADING);
    assert_eq!(rows, [SwitcherRow::Repository(other)]);
}

#[test]
fn the_plus_of_the_strip_starts_with_the_repositories_and_the_name_after_the_worktrees() {
    let repos = Repos::new();
    let (app, platform) = (repos.make("app"), repos.make("platform"));
    repos.opened(&platform);
    let mut rt = repos.window(&app);
    open_with(&mut rt, "btn-open-more");
    assert_eq!(
        headings(&rt.state),
        [RECENT_HEADING, "OPEN", "WORKTREES", "BRANCHES"]
    );
    let row = SwitcherRow::Repository(platform.clone());
    assert_eq!(rt.state.switcher_choice(), Some(row));
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    open_with(&mut rt, crate::frame_ui::NAME_BUTTON_KEY);
    assert_eq!(
        headings(&rt.state),
        ["OPEN", "WORKTREES", RECENT_HEADING, "BRANCHES"]
    );

    // It opens as an item of its own, as from Home, and is no repository to offer then.
    click(&mut rt, &switcher_repository_key(&platform));
    settle(&mut rt);
    assert!(!rt.state.open_pr.open);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
    assert_eq!(rt.state.open_items.items().len(), 2);
    open(&mut rt);
    assert_eq!(headings(&rt.state), ["OPEN", "WORKTREES", "BRANCHES"]);
}

#[test]
fn a_typed_path_opens_the_repository_that_is_there() {
    let repos = Repos::new();
    let (app, platform) = (repos.make("app"), repos.make("platform"));
    let mut rt = repos.window(&app);
    open(&mut rt);
    type_path(&mut rt, &platform.display().to_string());
    let folder = SwitcherRow::Folder(platform.clone());
    assert_eq!(headings(&rt.state)[0], FOLDER_HEADING);
    assert_eq!(rt.state.switcher_choice(), Some(folder.clone()));
    let shown = rt.state.config_paths.display(&platform);
    let name = accessible(&rt, TYPED_ROW_KEY).1;
    assert!(name.starts_with(&format!("Open {shown}")), "{name}");

    // A folder in it is the same repository, and the row says which one it opens.
    type_path(&mut rt, &platform.join("src").display().to_string());
    assert_eq!(rt.state.switcher_choice(), Some(folder));
    let name = accessible(&rt, TYPED_ROW_KEY).1;
    assert!(name.contains("The repository that folder is in"), "{name}");

    // A path that leads nowhere says so and is nothing to choose.
    let note = |rt: &Runtime<AppState>| group(&rt.state, FOLDER_HEADING);
    type_path(&mut rt, &platform.join("nowhere").display().to_string());
    let said = SwitcherRow::Note("No folder is at that path.".into());
    assert_eq!(note(&rt), [said]);
    assert_eq!(rt.state.switcher_choice(), None);
    type_path(&mut rt, &repos.folder.path().display().to_string());
    let said = SwitcherRow::Note("That folder is not in a Git repository.".into());
    assert_eq!(note(&rt), [said]);

    type_path(&mut rt, &platform.display().to_string());
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
    assert_eq!(rt.state.open_items.items().len(), 2);
}

#[test]
fn a_typed_path_is_looked_up_off_the_ui_thread_and_enter_does_not_wait_for_it() {
    let repos = Repos::new();
    let (app, platform) = (repos.make("app"), repos.make("platform"));
    // Its path holds the typed one, so it is in the list while that is not looked up yet.
    let within = repos.make("platform/within");
    repos.opened(&within);
    let mut rt = repos.window(&app);
    open(&mut rt);
    rt.state =
        std::mem::replace(&mut rt.state, window_app(repos.home.path(), &app)).load_in_background();
    rt.poll = None;
    type_path(&mut rt, &platform.display().to_string());
    assert!(!rt.state.poll_typed_folder(), "nothing waited for");
    let said = SwitcherRow::Note("Looking for that folder…".into());
    assert_eq!(group(&rt.state, FOLDER_HEADING), [said]);
    assert_eq!(
        rt.state.switcher_choice(),
        Some(SwitcherRow::Repository(within))
    );
    press(&mut rt, Key::Enter, plain());
    assert!(!rt.state.open_pr.open);
    rt.state.wait_for_repository_open();
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
}

#[test]
fn open_a_folder_is_in_sight_below_any_list_and_is_the_last_stop_of_the_arrows() {
    let repos = Repos::new();
    let app = repos.make("app");
    let platform = repos.make("platform");
    for at in 0..40 {
        let mut git = Command::new("git");
        git.args(["branch", &format!("idle/{at}")])
            .current_dir(&app);
        assert!(git.output().unwrap().status.success());
    }
    let mut rt = repos.window(&app);
    open(&mut rt);
    let (card, list, line) = (
        element_rect(&rt, SWITCHER_KEY),
        element_rect(&rt, SWITCHER_SCROLL_KEY),
        element_rect(&rt, OPEN_FOLDER_ROW_KEY),
    );
    assert!(
        line[1] >= list[1] + list[3] - 0.5,
        "{line:?} below {list:?}"
    );
    assert!(
        line[1] + line[3] <= card[1] + card[3],
        "{line:?} in {card:?}"
    );
    assert_eq!(accessible(&rt, OPEN_FOLDER_ROW_KEY).1, "Open a folder");

    // The arrows: after the last row, and from there back into the list.
    type_keys(&mut rt, "idle/7");
    settle(&mut rt);
    let branch = SwitcherRow::Branch("refs/heads/idle/7".into());
    assert_eq!(rt.state.switcher_choice(), Some(branch.clone()));
    press(&mut rt, Key::Down, plain());
    settle(&mut rt);
    assert_eq!(rt.state.switcher_choice(), Some(SwitcherRow::OpenFolder));
    assert_eq!(accessible(&rt, OPEN_FOLDER_ROW_KEY).2, ["checked"]);
    press(&mut rt, Key::Down, plain());
    assert_eq!(rt.state.switcher_choice(), Some(SwitcherRow::OpenFolder));
    press(&mut rt, Key::Up, plain());
    assert_eq!(rt.state.switcher_choice(), Some(branch));

    // `Tab` walks the list as the arrows do.
    press(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.switcher_choice(), Some(SwitcherRow::OpenFolder));

    // `Enter` on it is the folder picker, and what is chosen there is opened. The key works
    // from the field as it does everywhere else.
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(!rt.state.open_pr.open);
    assert_eq!(rt.file_dialog().unwrap().0, rune::FileDialogKind::Folder);
    rt.resolve_file_dialog(None).unwrap();
    settle(&mut rt);
    open(&mut rt);
    press(&mut rt, Key::Text("o".into()), open_chord());
    settle(&mut rt);
    assert!(!rt.state.open_pr.open);
    rt.resolve_file_dialog(Some(platform.clone())).unwrap();
    settle(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
}

#[test]
fn with_no_repository_open_the_switcher_opens_one_and_lists_none_twice() {
    let repos = Repos::new();
    let mut rt = polled_window(home_app(repos.home.path()));
    open(&mut rt);
    // Nothing was opened before: the folder picker is what there is.
    assert_eq!(rt.state.switcher_choice(), Some(SwitcherRow::OpenFolder));
    press(&mut rt, Key::Escape, plain());

    let app = repos.make("app");
    repos.opened(&app);
    let mut rt = polled_window(home_app(repos.home.path()));
    open(&mut rt);
    let row = SwitcherRow::Repository(app.clone());
    assert_eq!(group(&rt.state, RECENT_HEADING), [row]);
    let numbers = crate::pull_request_ui::OPEN_PR_REPOSITORIES_KEY;
    assert!(rt.find(numbers).is_none());
    // A number is opened in one of them, so then they are listed for that.
    type_keys(&mut rt, "41");
    settle(&mut rt);
    assert!(rt.find(numbers).is_some());
    assert!(!headings(&rt.state).contains(&RECENT_HEADING));

    type_path(&mut rt, "");
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert_eq!(rt.state.open_items.items().len(), 1);
}

#[test]
fn another_repository_from_the_switcher_asks_before_text_is_lost() {
    let repos = Repos::new();
    let (app, platform) = (repos.make("app"), repos.make("platform"));
    repos.opened(&platform);
    let mut rt = repos.window(&app);
    rt.update(|s, _| s.assistant_input = rune::TextEdit::new("what does this"));
    open(&mut rt);
    click(&mut rt, &switcher_repository_key(&platform));
    settle(&mut rt);
    assert!(rt.state.switch_awaits_answer());
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.assistant_input.text, "what does this");
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
}

/// `Enter` leads to the same place whether the pasted path was looked up by then or not.
#[test]
fn a_path_of_the_repository_on_screen_leads_to_what_is_checked_out_there() {
    use crate::strip_ui::OpenKind;
    use glintdiff_core::git::DiffTarget;
    let repos = Repos::new();
    let app = repos.make("app");
    let mut paths = Vec::from([app.clone(), app.join("src")]);
    paths.extend(repos.link_to(&app));
    let kind = |rt: &Runtime<AppState>| {
        let id = rt.state.open_items.active().expect("an item");
        rt.state.open_items.get(id).unwrap().title.kind
    };
    for path in paths {
        for looked_up in [false, true] {
            let case = format!("{} {looked_up}", path.display());
            let mut rt = repos.window(&app);
            rt.update(|s, _| s.request_target_switch(DiffTarget::UncommittedOnly));
            settle(&mut rt);
            open(&mut rt);
            rt.update(|s, _| s.compare_branch("refs/heads/main"));
            settle(&mut rt);
            assert_eq!(kind(&rt), OpenKind::Comparison, "{case}");

            open(&mut rt);
            let poll = rt.poll.take();
            rt.state.open_pr.input = rune::TextEdit::new(path.display().to_string());
            if looked_up {
                rt.poll = poll;
                settle(&mut rt);
            }
            assert_eq!(rt.state.typed_folder_not_looked_at().is_none(), looked_up);
            press(&mut rt, Key::Enter, plain());
            rt.poll = poll;
            settle(&mut rt);
            assert_ne!(kind(&rt), OpenKind::Comparison, "{case}");
            assert_eq!(rt.state.open_items.items().len(), 2, "{case}");
            let shown = &rt.state.workspace.as_ref().unwrap().target;
            assert_eq!(
                *shown,
                DiffTarget::UncommittedOnly,
                "{case}: as it was left"
            );
        }
    }
}

/// The same for a repository whose item is in the strip and not on screen.
#[test]
fn a_path_of_another_open_item_leads_to_that_item_as_it_was_left() {
    use glintdiff_core::git::DiffTarget;
    let repos = Repos::new();
    let (app, platform) = (repos.make("app"), repos.make("platform"));
    let mut paths = Vec::from([app.clone()]);
    paths.extend(repos.link_to(&app));
    let cases = paths
        .into_iter()
        .flat_map(|path| [(path.clone(), false), (path, true)]);
    for (path, looked_up) in cases {
        let case = format!("{} {looked_up}", path.display());
        let mut rt = repos.window(&app);
        rt.update(|s, _| s.request_target_switch(DiffTarget::UncommittedOnly));
        settle(&mut rt);
        rt.update(|s, _| s.open_repository(platform.clone()));
        settle(&mut rt);
        assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));

        open(&mut rt);
        let poll = rt.poll.take();
        rt.state.open_pr.input = rune::TextEdit::new(path.display().to_string());
        if looked_up {
            rt.poll = poll;
            settle(&mut rt);
        }
        press(&mut rt, Key::Enter, plain());
        rt.poll = poll;
        settle(&mut rt);
        assert_eq!(
            open_repository_path(&rt.state),
            Some(canonical(&app)),
            "{case}"
        );
        assert_eq!(rt.state.open_items.items().len(), 2, "{case}");
        let shown = &rt.state.workspace.as_ref().unwrap().target;
        assert_eq!(*shown, DiffTarget::UncommittedOnly, "{case}");
    }
}

/// Windows signs in at the machine a path names: typing one asks nobody.
#[cfg(windows)]
#[test]
fn a_path_on_another_machine_is_not_looked_up_while_it_is_typed() {
    let repos = Repos::new();
    let mut rt = repos.window(&repos.make("app"));
    open(&mut rt);
    let path = r"\\host.invalid\share\app";
    type_path(&mut rt, path);
    let said = SwitcherRow::Note("That is on another machine. Press Enter to look there.".into());
    assert_eq!(group(&rt.state, FOLDER_HEADING), [said]);
    let asked = rt.state.typed_folder_not_looked_at();
    assert_eq!(asked, Some(std::path::PathBuf::from(path)), "not looked at");
}
