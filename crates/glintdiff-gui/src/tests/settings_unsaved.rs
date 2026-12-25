//! Settings: a change that is in use and not in `config.toml`, because it could not be written.
//! What its row says, what the reader can do about it, and what is asked before the window
//! closes.

use super::settings::{SettingsFile, retype, show, start, window_at};
use super::*;
use crate::quit_ui::QUIT_DISCARD_KEY;
use crate::settings::apply::rows_that_differ;
use crate::settings::{RowRef, SettingsSection};
use glintdiff_core::config::{AppConfig, AssistantBackend, GitHubBackend};
use glintdiff_core::provider_setup::ConnectionMethod;
use glintdiff_core::review_queue::QueueView;
use glintdiff_core::review_queue::view_settings::ViewForm;
use glintdiff_core::settings_changes::{EntryTable, SettingId};
use rune::{QuitReason, QuitResponse};

const CONTEXT: &str = "settings-context-lines";
const WHITESPACE: &str = "settings-diff-ws";
const LINE: &str = "settings-not-saved";
const UNDO: &str = "settings-undo";

/// Whether the file can be written.
fn writable(file: &SettingsFile, on: bool) {
    let mut permissions = std::fs::metadata(&file.path).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(!on);
    std::fs::set_permissions(&file.path, permissions).unwrap();
}

fn set_context(rt: &mut Runtime<AppState>, lines: usize) {
    rt.update(move |s, _| {
        assert!(s.change_setting(SettingId::ContextLines, |c| c.diff.context_lines = lines));
    });
    settle(rt);
}

fn note(rt: &Runtime<AppState>, row: &str) -> Option<String> {
    let key = format!("{row}-failed");
    rt.find(&key).map(|_| text_of_key(rt, &key))
}

/// A window whose change to 7 lines could not be written to a file that says 5.
fn with_an_unsaved_change(fx: &Fixture) -> (SettingsFile, Runtime<AppState>) {
    let file = SettingsFile::new("[diff]\ncontext_lines = 5\n");
    writable(&file, false);
    let mut rt = window_at(start(fx, &file), SettingsSection::Diff);
    set_context(&mut rt, 7);
    writable(&file, true);
    (file, rt)
}

// ----- What the row says and offers ------------------------------------------------------------

#[test]
fn a_change_that_is_not_saved_is_written_only_when_try_again_is_pressed() {
    let fx = create_fixture();
    let (file, mut rt) = with_an_unsaved_change(&fx);
    let said = note(&rt, CONTEXT).unwrap();
    assert!(
        said.contains("Not saved: ") && said.contains("read-only"),
        "{said}"
    );
    assert_eq!(rt.state.app_config.diff.context_lines, 7);

    // Not the next change, and not Settings that is opened, writes it.
    click_shown(&mut rt, &format!("{WHITESPACE}-control"));
    assert!(file.config().diff.ignore_whitespace);
    rt.update(|s, _| s.close_settings());
    show(&mut rt, SettingsSection::Diff);
    assert_eq!(file.config().diff.context_lines, 5);
    assert_eq!(rt.state.app_config.diff.context_lines, 7);
    assert!(note(&rt, CONTEXT).is_some());
    assert!(note(&rt, WHITESPACE).is_none());
    assert!(
        rt.find(&format!("{CONTEXT}-use-file")).is_none(),
        "it says nothing else"
    );

    click_shown(&mut rt, &format!("{CONTEXT}-try-again"));
    assert_eq!(file.config().diff.context_lines, 7);
    assert!(note(&rt, CONTEXT).is_none());
    assert!(rt.find(LINE).is_none());
}

#[test]
fn trying_again_in_vain_keeps_the_keyboard_and_in_the_end_gives_it_to_the_row() {
    let fx = create_fixture();
    let (file, mut rt) = with_an_unsaved_change(&fx);
    let button = format!("{CONTEXT}-try-again");
    writable(&file, false);
    rt.update({
        let button = button.clone();
        |_, tx| tx.focus(button, true)
    });
    settle(&mut rt);
    for _ in 0..2 {
        window_key(&mut rt, Key::Enter, plain());
        settle(&mut rt);
        assert!(field_has_focus(&rt, &button));
        assert!(note(&rt, CONTEXT).is_some());
        assert_eq!(rt.state.app_config.diff.context_lines, 7);
    }
    writable(&file, true);
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(file.config().diff.context_lines, 7);
    assert!(field_has_focus(&rt, CONTEXT));
}

#[test]
fn a_value_the_file_has_by_then_is_said_and_can_be_taken_or_overruled() {
    let fx = create_fixture();
    for takes_it in [true, false] {
        // The file is damaged when the app starts, and mended by hand later.
        let file = SettingsFile::new("[diff\ncontext_lines = 12\n");
        let mut rt = window_at(start(&fx, &file), SettingsSection::Diff);
        set_context(&mut rt, 7);
        std::fs::write(&file.path, "[diff]\ncontext_lines = 12\n").unwrap();
        rt.update(|s, _| s.close_settings());
        show(&mut rt, SettingsSection::Diff);
        let said = note(&rt, CONTEXT).unwrap();
        assert!(said.contains("The file says 12"), "{said}");
        assert_eq!(rt.state.app_config.diff.context_lines, 7, "it is in use");
        assert_eq!(file.config().diff.context_lines, 12);

        let (button, lines) = if takes_it {
            ("use-file", 12)
        } else {
            ("try-again", 7)
        };
        click_shown(&mut rt, &format!("{CONTEXT}-{button}"));
        assert_eq!(rt.state.app_config.diff.context_lines, lines);
        assert_eq!(rt.state.diff_opts.context_lines, lines);
        assert_eq!(file.config().diff.context_lines, lines);
        assert!(note(&rt, CONTEXT).is_none());
    }
}

#[test]
fn a_value_the_row_has_not_said_is_said_before_it_is_overwritten() {
    let fx = create_fixture();
    let (file, mut rt) = with_an_unsaved_change(&fx);
    std::fs::write(&file.path, "[diff]\ncontext_lines = 15\n").unwrap();
    let again = format!("{CONTEXT}-try-again");
    click_shown(&mut rt, &again);
    assert_eq!(file.config().diff.context_lines, 15);
    let said = note(&rt, CONTEXT).unwrap();
    assert!(said.contains("The file says 15"), "{said}");
    click_shown(&mut rt, &again);
    assert_eq!(file.config().diff.context_lines, 7);
    assert!(note(&rt, CONTEXT).is_none());
}

#[test]
fn what_the_file_says_never_shows_a_secret() {
    let fx = create_fixture();
    let file = SettingsFile::new("[github\n");
    let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
    retype(&mut rt, "settings-github-token-input", "MY_TOKEN");
    window_key(&mut rt, Key::Enter, plain());
    let raw = "ghp_0123456789abcdefghij0123456789abcdef";
    std::fs::write(&file.path, format!("[github]\ntoken_env = \"{raw}\"\n")).unwrap();
    show(&mut rt, SettingsSection::General);
    rt.update(|s, _| s.read_settings_file());
    show(&mut rt, SettingsSection::Providers);
    let said = note(&rt, "settings-github-token").unwrap();
    assert!(said.contains("The file says something else."), "{said}");
    assert!(!drawn_text(&rt).contains("ghp_"));
}

#[test]
fn a_later_change_of_the_setting_that_is_written_ends_the_note() {
    let fx = create_fixture();
    let (file, mut rt) = with_an_unsaved_change(&fx);
    std::fs::write(&file.path, "[diff]\ncontext_lines = 12\n").unwrap();
    set_context(&mut rt, 9);
    assert_eq!(file.config().diff.context_lines, 9);
    assert_eq!(rt.state.app_config.diff.context_lines, 9);
    assert!(note(&rt, CONTEXT).is_none());
}

// ----- What was just changed is written ----------------------------------------------------------

/// A server with a login, as a reader has it in a file that is damaged for now.
const THEIR_SERVER: &str = "[mcp_servers.github]\ntransport = \"stdio\"\n\
    command = \"their-server\"\nenv = { KEY = \"theirs\" }\n";
const SERVER: &str = "settings-github-mcp-server";
const METHOD: &str = "settings-github-method";

fn enter_server(rt: &mut Runtime<AppState>, text: &str) {
    retype(rt, &format!("{SERVER}-input"), text);
    window_key(rt, Key::Enter, plain());
    settle(rt);
}

#[test]
fn a_value_chosen_last_is_written_also_when_the_file_had_it_before() {
    let fx = create_fixture();
    let (file, mut rt) = with_an_unsaved_change(&fx);
    std::fs::write(&file.path, "[diff]\ncontext_lines = 12\n").unwrap();
    set_context(&mut rt, 5);
    assert_eq!(file.config().diff.context_lines, 5);
    assert_eq!(rt.state.app_config.diff.context_lines, 5);
    assert!(note(&rt, CONTEXT).is_none());
}

#[test]
fn a_change_takes_nothing_along_that_was_not_saved_before() {
    let fx = create_fixture();
    // Damaged when the app starts, and read-only for a while.
    for damaged in [true, false] {
        let good = format!("[ui]\ntheme = \"nord\"\n\n{THEIR_SERVER}");
        let file = SettingsFile::new(&if damaged {
            format!("[diff\n{good}")
        } else {
            "[ui]\ntheme = \"nord\"\n".to_string()
        });
        writable(&file, damaged);
        let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
        click_shown(&mut rt, &format!("{METHOD}-choice/segment1"));
        enter_server(&mut rt, "my-server");
        // The entry of the server and the way to connect are one change of two rows.
        assert!(note(&rt, METHOD).is_some() && note(&rt, SERVER).is_some());
        writable(&file, true);
        std::fs::write(&file.path, &good).unwrap();

        // Another way to connect is written, and the server of the file is left alone.
        click_shown(&mut rt, &format!("{METHOD}-choice/segment0"));
        assert_eq!(file.config().github.backend, GitHubBackend::GhCliOrRest);
        assert!(file.text().contains(THEIR_SERVER), "{}", file.text());
        assert!(
            note(&rt, METHOD).is_none(),
            "{:?}",
            rt.state.settings.failed
        );
        let failed: Vec<&RowRef> = rt.state.settings.failed.keys().collect();
        assert_eq!(failed.len(), 1, "{failed:?}");
        rt.update(|s, _| s.show_unsaved_settings());
        settle(&mut rt);
        assert!(
            drawn_text(&rt).contains("The file says"),
            "{}",
            drawn_text(&rt)
        );

        // The reader takes the file's server, or their own after they were told of the other.
        let of = failed_row(&rt);
        rt.update(move |s, _| {
            if damaged {
                s.use_file_value(&of);
            } else {
                s.try_settings_again(Some(&of));
            }
        });
        settle(&mut rt);
        assert_eq!(
            file.text().contains(THEIR_SERVER),
            damaged,
            "{}",
            file.text()
        );
        assert_eq!(rt.state.app_config, file.config());
        assert!(rt.state.settings.failed.is_empty());
    }
}

fn failed_row(rt: &Runtime<AppState>) -> RowRef {
    rt.state.settings.failed.keys().next().unwrap().clone()
}

#[test]
fn a_row_that_comes_on_screen_says_that_its_value_is_not_saved() {
    use glintdiff_core::assistant_setup::{AssistantField, set_choice_index};
    let fx = create_fixture();
    let file = SettingsFile::new("[assistant]\nbackend = \"openai\"\n");
    writable(&file, false);
    let mut rt = window_at(start(&fx, &file), SettingsSection::Assistant);
    rt.update(|s, _| {
        let command = SettingId::Assistant(AssistantField::AcpCommand);
        assert!(s.change_setting(command, |c| c.assistant.acp.command = "my-agent".into()));
        assert!(s.change_assistant(AssistantField::Backend, |assistant| {
            set_choice_index(assistant, AssistantField::Backend, 4);
        }));
    });
    settle(&mut rt);
    for row in ["backend", "acp-agent", "acp-command"] {
        let row = format!("settings-assistant-{row}");
        assert!(note(&rt, &row).is_some(), "{row}: {}", drawn_text(&rt));
    }
    writable(&file, true);
    click_shown(&mut rt, "settings-assistant-acp-agent-try-again");
    assert_eq!(file.config().assistant.acp.command, "my-agent");
    assert!(note(&rt, "settings-assistant-acp-command").is_none());
    assert!(note(&rt, "settings-assistant-backend").is_some());
}

#[test]
fn a_try_again_does_not_undo_the_change_that_is_on_its_way() {
    let fx = create_fixture();
    let (file, rt) = with_an_unsaved_change(&fx);
    let mut state = rt.state;
    state = state.load_in_background();
    let lock = std::fs::File::create(file.path.with_file_name(".config.toml.lock")).unwrap();
    lock.lock().unwrap();
    state.change_setting(SettingId::ContextLines, |c| c.diff.context_lines = 9);
    state.try_settings_again(None);
    drop(lock);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while state.settings.writes.is_writing() {
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(5));
        state.poll_settings_writes();
    }
    assert_eq!(file.config().diff.context_lines, 9);
    assert_eq!(state.app_config, file.config());
    assert!(state.settings.failed.is_empty());
}

/// A press or an entry in Settings, as the rows do it.
fn change_something(s: &mut AppState, what: usize, v: usize) {
    use glintdiff_core::assistant_setup::{self, AssistantField};
    use glintdiff_core::provider_setup::{ProviderKind, SetupField};
    let github = |field| SettingId::Provider(ProviderKind::GitHub, field);
    let kind = ProviderKind::GitHub;
    let _ = match what {
        0 => s.change_setting(SettingId::ContextLines, |c| c.diff.context_lines = v),
        1 => s.change_setting(SettingId::IgnoreWhitespace, |c| {
            c.diff.ignore_whitespace = !c.diff.ignore_whitespace;
        }),
        2 => s.change_setting(SettingId::EditorCommand, |c| {
            c.editor.command = (!v.is_multiple_of(3)).then(|| format!("editor-{}", v % 3));
        }),
        3 => s.change_provider(kind, github(SetupField::Method), |form| {
            form.set_method_index(v % 2);
        }),
        4 | 5 => {
            // Typed, and answered with either button when it is asked about.
            let typed = [
                "one-server",
                "one-server --all",
                "two-server",
                "https://three.example.com/mcp",
            ][v % 4];
            let id = github(SetupField::McpServer);
            let field = s.settings.texts.entry(id).or_default();
            field.edit = rune::TextEdit::new(typed);
            s.commit_setting_text(id) || {
                if v.is_multiple_of(5) {
                    s.drop_typed(id);
                }
                s.apply_setting_text(id)
            }
        }
        6 => s.change_setting(SettingId::ReviewQueueViews, |c| {
            let name = ["Mine", "Theirs", "Ours"][v % 3];
            let views = &mut c.review_queue.views;
            match views.iter().position(|view| view.name == name) {
                Some(at) => drop(views.remove(at)),
                None => views.push(QueueView {
                    name: name.into(),
                    query: "author:@me".into(),
                }),
            }
        }),
        7 => s.change_assistant(AssistantField::Backend, |assistant| {
            assistant_setup::set_choice_index(assistant, AssistantField::Backend, v % 5);
        }),
        8 => {
            let id = SettingId::Assistant(AssistantField::AcpCommand);
            let field = s.settings.texts.entry(id).or_default();
            field.edit = rune::TextEdit::new(format!("agent-{}", v % 3));
            s.commit_setting_text(id)
        }
        _ => {
            s.reset_setting_row(&RowRef::Entry(EntryTable::McpServers, "linear".into()));
            true
        }
    };
}

/// A window, another app and an editor change one file, which is read-only or damaged now and
/// then. A row that says nothing is a row whose value is in the file, what was just changed is in
/// the file or its row says so, and no other value of the file is touched.
#[test]
fn a_row_that_says_nothing_has_its_value_in_the_file_whatever_happens() {
    let fx = create_fixture();
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut dice = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let mut noted = 0;
    for round in 0..12 {
        let file = SettingsFile::new(
            "# top\n[diff]\ncontext_lines = 5 # five\n\n[github]\nbackend = \"mcp\"\n\n\
             [mcp_servers.github]\ntransport = \"stdio\"\ncommand = \"one-server\"\n\
             env = { KEY = \"of one\" }\n\n[mcp_servers.linear]\ntransport = \"stdio\"\n\
             command = \"npx\"\n",
        );
        let mut s = start(&fx, &file);
        let mut good: Option<String> = None;
        let mut read_only = false;
        for step in 0..40 {
            let (what, v) = (dice(18), dice(20));
            let when = format!("round {round}, step {step}: {what} with {v}");
            let text = file.text();
            let seen = AppConfig::load_from(&file.path).ok();
            let mut of = None;
            match what {
                0..=9 => {
                    let before = s.app_config.clone();
                    change_something(&mut s, what, v);
                    let rows = rows_that_differ(&before, &s.app_config);
                    if rows.is_empty() {
                        // It was that already, and nothing was written or read.
                        continue;
                    }
                    of = Some(rows);
                }
                10 if !s.settings.failed.is_empty() => s.try_settings_again(None),
                11 if !s.settings.failed.is_empty() => {
                    let rows: Vec<RowRef> = s.settings.failed.keys().cloned().collect();
                    let row = &rows[v % rows.len()];
                    if v % 2 == 0 {
                        s.try_settings_again(Some(row));
                    } else {
                        s.use_file_value(row);
                    }
                }
                12 | 13 => {
                    writable(&file, true);
                    read_only = false;
                    if let Some(good) = good.take() {
                        std::fs::write(&file.path, good).unwrap();
                    }
                    s.read_settings_file();
                }
                14 if good.is_none() && !read_only => {
                    s.read_settings_file();
                    std::fs::write(&file.path, format!("{text}\n[diff\n")).unwrap();
                    good = Some(text.clone());
                    s.read_settings_file();
                }
                15 if good.is_none() => {
                    writable(&file, false);
                    read_only = true;
                    s.read_settings_file();
                }
                16 | 17 if good.is_none() && !read_only => {
                    // Another app, which this one has not heard of before its next change.
                    let changed = s.config_paths.update(|c| {
                        c.diff.context_lines = v;
                        if v % 3 == 0 {
                            c.mcp_servers.insert(
                                "github".into(),
                                glintdiff_core::config::McpServerConfig::Stdio {
                                    command: format!("their-server-{}", v % 2),
                                    args: Vec::new(),
                                    env: [("KEY".to_string(), "theirs".to_string())].into(),
                                },
                            );
                        }
                        true
                    });
                    changed.unwrap();
                    continue;
                }
                _ => continue,
            }
            let notes: Vec<&RowRef> = s.settings.failed.keys().collect();
            noted += notes.len();
            if what < 12 && (good.is_some() || read_only) {
                assert_eq!(file.text(), text, "written, {when}");
            }
            // Of a damaged file, what it said when it was read last.
            let now = match &good {
                Some(good) => SettingsFile::new(good).config(),
                None => file.config(),
            };
            let differ = rows_that_differ(&now, &s.app_config);
            let silent: Vec<&RowRef> = differ.iter().filter(|row| !notes.contains(row)).collect();
            assert!(silent.is_empty(), "{silent:?} say nothing, {when}");
            if notes.is_empty() {
                assert_eq!(s.app_config, now, "{when}");
            }
            if let (Some(of), Some(seen)) = (of, seen) {
                let written = rows_that_differ(&seen, &now);
                let others: Vec<&RowRef> = written.iter().filter(|r| !of.contains(r)).collect();
                // Another app's change is in the app by now, so it is in none of these.
                assert!(others.is_empty(), "{others:?} was written too, {when}");
            }
        }
        writable(&file, true);
    }
    assert!(noted > 100, "too little was not saved: {noted}");
}

// ----- All of them -----------------------------------------------------------------------------

#[test]
fn every_page_says_how_many_are_not_saved_and_leads_to_them() {
    let fx = create_fixture();
    let (file, mut rt) = with_an_unsaved_change(&fx);
    writable(&file, false);
    assert_eq!(
        text_of_key(&rt, "settings-not-saved-text"),
        "✗ 1 setting is not saved."
    );
    show(&mut rt, SettingsSection::Editor);
    retype(&mut rt, "settings-editor-command-input", "zed --wait");
    window_key(&mut rt, Key::Enter, plain());
    for section in SettingsSection::ALL {
        show(&mut rt, section);
        assert_eq!(
            text_of_key(&rt, "settings-not-saved-text"),
            "✗ 2 settings are not saved.",
            "{section:?}"
        );
    }

    show(&mut rt, SettingsSection::Assistant);
    click_shown(&mut rt, "settings-not-saved-show");
    assert_eq!(
        text_of_key(&rt, "settings-heading"),
        "Settings that are not saved"
    );
    assert!(note(&rt, CONTEXT).is_some() && note(&rt, "settings-editor-command").is_some());
    assert!(rt.find(WHITESPACE).is_none());

    // One that is saved leaves the list, and the last one ends it.
    writable(&file, true);
    click_shown(&mut rt, &format!("{CONTEXT}-try-again"));
    assert!(rt.find(CONTEXT).is_none());
    assert!(note(&rt, "settings-editor-command").is_some());
    click_shown(&mut rt, "settings-not-saved-try-again");
    assert!(rt.find(LINE).is_none());
    assert_eq!(text_of_key(&rt, "settings-heading"), "Assistant");
    let saved = file.config();
    assert_eq!(saved.diff.context_lines, 7);
    assert_eq!(saved.editor.command.as_deref(), Some("zed --wait"));
    assert_eq!(rt.state.app_config, saved);
    assert!(!rt.state.settings.unsaved_only);
}

#[test]
fn a_removed_entry_that_is_not_saved_has_a_row_of_its_own() {
    let fx = create_fixture();
    let file =
        SettingsFile::new("[mcp_servers.linear]\ntransport = \"stdio\"\ncommand = \"npx\"\n");
    writable(&file, false);
    let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
    click_shown(&mut rt, "settings-entry-mcp-server-linear-reset");
    let row = "settings-not-saved-MCP server \"linear\"";
    assert!(note(&rt, row).is_some(), "{}", drawn_text(&rt));
    writable(&file, true);
    click_shown(&mut rt, &format!("{row}-try-again"));
    assert!(file.config().mcp_servers.is_empty());
    assert!(rt.find(row).is_none());
}

#[test]
fn a_saved_view_leaves_one_that_is_not_saved_alone() {
    let fx = create_fixture();
    let file = SettingsFile::new("[review_queue]\nenabled = true\n");
    let mut rt = window_at(start(&fx, &file), SettingsSection::QueueViews);
    writable(&file, false);
    rt.update(|s, _| {
        s.change_setting(SettingId::ReviewQueueViews, |c| {
            c.review_queue.views.push(QueueView {
                name: "Waiting".into(),
                query: "author:@me".into(),
            });
        });
    });
    writable(&file, true);
    rt.update(|s, _| {
        let mut form = ViewForm::default();
        form.begin_add();
        form.draft.name = "Small ones".into();
        form.draft.query = "is:draft".into();
        s.write_saved_view(form, None);
    });
    settle(&mut rt);
    let names = |config: &AppConfig| -> Vec<String> {
        let views = &config.review_queue.views;
        views.iter().map(|view| view.name.clone()).collect()
    };
    assert!(names(&rt.state.app_config).contains(&"Waiting".to_string()));
    let saved = names(&file.config());
    assert!(saved.contains(&"Small ones".to_string()) && !saved.contains(&"Waiting".to_string()));

    click_shown(&mut rt, "settings-not-saved-try-again");
    let saved = names(&file.config());
    assert!(saved.contains(&"Small ones".to_string()) && saved.contains(&"Waiting".to_string()));
    assert_eq!(names(&rt.state.app_config), saved);
    assert!(rt.find(LINE).is_none());
}

// ----- Undo ------------------------------------------------------------------------------------

#[test]
fn undo_takes_back_what_was_never_written() {
    let fx = create_fixture();
    let text = "[comments]\nlabels = [ { name = \"idea\" }, { name = \"todo\" } ]\n\n\
                [mcp_servers.linear]\ntransport = \"stdio\"\ncommand = \"npx\" # mine\n";
    let file = SettingsFile::new(text);
    writable(&file, false);
    let mut rt = window_at(start(&fx, &file), SettingsSection::Comments);
    let before = rt.state.app_config.clone();
    click_shown(&mut rt, "settings-label-entry-0-remove");
    assert_ne!(rt.state.app_config.comments, before.comments);
    click_shown(&mut rt, UNDO);
    assert_eq!(rt.state.app_config, before);
    assert!(rt.find(LINE).is_none(), "the file has it");

    show(&mut rt, SettingsSection::Providers);
    click_shown(&mut rt, "settings-entry-mcp-server-linear-reset");
    assert!(rt.state.app_config.mcp_servers.is_empty());
    click_shown(&mut rt, UNDO);
    assert_eq!(rt.state.app_config, before);
    assert!(rt.find(LINE).is_none());
    writable(&file, true);
    rt.update(|s, _| s.finish_settings_writes());
    assert_eq!(file.text(), text);
}

/// A login that belongs to one address never goes to another one.
#[test]
fn undo_of_a_removed_server_brings_back_that_server_and_nothing_of_another() {
    let fx = create_fixture();
    let file = SettingsFile::new(
        "[mcp_servers.linear]\ntransport = \"streamable_http\"\nurl = \"https://one.example.com\"\n",
    );
    let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
    let before = file.config().mcp_servers;
    click_shown(&mut rt, "settings-entry-mcp-server-linear-reset");
    // Another app gives the name to a server of its own.
    std::fs::write(
        &file.path,
        "[mcp_servers.linear]\ntransport = \"streamable_http\"\nurl = \"https://two.example.com\"\n\
         bearer_token_env = \"TWO_TOKEN\"\n\n[mcp_servers.linear.headers]\n\
         Authorization = \"secret of two\"\n",
    )
    .unwrap();
    let theirs = file.text();
    click_shown(&mut rt, UNDO);
    // Their login is not taken out before the reader was told of it.
    assert_eq!(file.text(), theirs);
    let row = "settings-entry-mcp-server-linear";
    let said = note(&rt, row).unwrap_or_else(|| panic!("{}", drawn_text(&rt)));
    assert!(said.contains("with a login of its own"), "{said}");
    click_shown(&mut rt, &format!("{row}-try-again"));
    assert_eq!(file.config().mcp_servers, before, "{}", file.text());
    assert!(!file.text().contains("two"), "{}", file.text());
}

#[test]
fn a_command_shows_as_its_program_alone() {
    let fx = create_fixture();
    let text = "[assistant]\nbackend = \"acp\"\n\n[assistant.acp]\n\
                command = \"/opt/tools/my-agent --api-key sk-test-0123456789\"\n";
    for (press, said) in [
        (
            "settings-assistant-acp-agent-choice-1",
            "settings-assistant-agent-notice",
        ),
        (
            "settings-assistant-acp-command-reset",
            "settings-assistant-open-agent",
        ),
    ] {
        let file = SettingsFile::new(text);
        let mut rt = window_at(start(&fx, &file), SettingsSection::Assistant);
        click_shown(&mut rt, press);
        let said = text_of_key(&rt, said);
        assert!(said.contains("“my-agent”"), "{said}");
        assert!(
            !said.contains("sk-test") && !said.contains("--api-key"),
            "{said}"
        );
    }
}

// ----- Providers and the assistant ------------------------------------------------------------

/// The forms show the connections of the file, also when a setting was changed before Settings
/// was opened for the first time.
#[test]
fn a_change_outside_settings_leaves_the_connections_as_they_are() {
    let fx = create_fixture();
    let file = SettingsFile::new(
        "[github]\nbackend = \"mcp\"\n\n[mcp_servers.github]\ntransport = \"stdio\"\n\
         command = \"github-mcp\"\n\n[atlassian]\nbackend = \"mcp\"\n\n[mcp_servers.atlassian]\n\
         transport = \"streamable_http\"\nurl = \"https://mcp.example.com\"\n",
    );
    let mut state = start(&fx, &file);
    state.turn_on_review_queue();
    let mut rt = window_at(state, SettingsSection::Providers);
    let forms = &rt.state.settings.providers;
    assert_eq!(forms.github.method, ConnectionMethod::Mcp);
    assert_eq!(forms.github.mcp_server, "github-mcp");
    assert_eq!(forms.atlassian.method, ConnectionMethod::Mcp);
    assert_eq!(forms.atlassian.mcp_server, "https://mcp.example.com");
    let servers = file.config().mcp_servers;
    retype(
        &mut rt,
        "settings-github-mcp-server-input",
        "github-mcp --all",
    );
    window_key(&mut rt, Key::Enter, plain());
    let saved = file.config();
    assert_eq!(saved.github.backend, GitHubBackend::Mcp);
    assert_eq!(saved.mcp_servers["atlassian"], servers["atlassian"]);
}

#[test]
fn reset_these_names_everything_that_goes_also_while_an_agent_is_being_chosen() {
    let fx = create_fixture();
    let file = SettingsFile::new(
        "[assistant]\nbackend = \"acp\"\n\n[assistant.acp]\ncommand = \"my-agent --flag\"\n",
    );
    let mut rt = window_at(start(&fx, &file), SettingsSection::Assistant);
    let ask = |rt: &mut Runtime<AppState>| {
        click_shown(rt, "settings-reset-section-btn");
        (0..)
            .map(|at| format!("settings-reset-name-{at}"))
            .take_while(|key| rt.find(key).is_some())
            .map(|key| text_of_key(rt, &key))
            .collect::<Vec<_>>()
    };
    let before = ask(&mut rt);
    click(&mut rt, "settings-reset-keep");
    settle(&mut rt);
    click_shown(&mut rt, "settings-assistant-acp-command-reset");
    let choosing = ask(&mut rt);
    assert!(
        before.iter().any(|name| name.contains("ommand")),
        "{before:?}"
    );
    for name in before {
        assert!(choosing.contains(&name), "{name} is not in {choosing:?}");
    }
    click(&mut rt, "settings-reset-confirm");
    settle(&mut rt);
    assert!(!file.text().contains("my-agent"));
}

#[test]
fn the_app_never_runs_with_an_assistant_that_cannot_be_started() {
    let fx = create_fixture();
    let backend = "settings-assistant-backend";
    let file = SettingsFile::new(
        "[assistant]\nbackend = \"claude_code\"\n\n[assistant.acp]\ncommand = \"my-agent\"\n",
    );
    let mut rt = window_at(start(&fx, &file), SettingsSection::Assistant);
    // Another app takes the command away before the agent is chosen here.
    let theirs = "[assistant]\nbackend = \"claude_code\"\n";
    std::fs::write(&file.path, theirs).unwrap();
    click_shown(&mut rt, &format!("{backend}-choice-4"));
    let runs = &rt.state.app_config.assistant;
    assert_eq!(runs.backend, AssistantBackend::ClaudeCode);
    let said = text_of_key(&rt, &format!("{backend}-refused"));
    assert!(said.contains("no command that starts the agent"), "{said}");
    assert_eq!(file.text(), theirs);
    assert!(rt.find(LINE).is_none(), "nothing of it is in use");

    // It stops no other change, and a command makes it whole.
    click_shown(&mut rt, "settings-assistant-persist-history-control");
    assert!(!file.config().assistant.persist_history);
    retype(
        &mut rt,
        "settings-assistant-acp-command-input",
        "their-agent",
    );
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    let saved = file.config().assistant;
    assert_eq!(saved.backend, AssistantBackend::Acp);
    assert_eq!(saved.acp.command, "their-agent");
    assert_eq!(rt.state.app_config.assistant, saved);

    // The file itself can come to have one: the assistant from before answers.
    std::fs::write(&file.path, "[assistant]\nbackend = \"acp\"\n").unwrap();
    rt.update(|s, _| s.read_settings_file());
    settle(&mut rt);
    assert_eq!(rt.state.app_config.assistant.acp.command, "their-agent");
    assert_eq!(file.text(), "[assistant]\nbackend = \"acp\"\n");
}

// ----- The window closes -----------------------------------------------------------------------

#[test]
fn a_quit_names_what_is_not_saved() {
    let fx = create_fixture();
    let file = SettingsFile::new("[diff\n");
    let mut rt = quit_window_runtime(start(&fx, &file));
    set_context(&mut rt, 9);
    rt.update(|s, _| {
        s.change_setting(SettingId::EditorCommand, |c| {
            c.editor.command = Some("zed --wait".into());
        });
    });
    for _ in 0..2 {
        assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
        frames(&mut rt);
        let drawn = drawn_text(&rt);
        for line in [
            "Settings, Diff & navigation: Context lines",
            "Settings, Editor: Command",
        ] {
            assert!(drawn.contains(line), "{drawn}");
        }
        window_key(&mut rt, Key::Escape, plain());
        frames(&mut rt);
        assert_eq!(rt.take_shell_request(), None);
        // The file is mended: nothing is written by asking to quit.
        std::fs::write(&file.path, "").unwrap();
    }
    assert_eq!(file.text(), "");

    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
    frames(&mut rt);
    click(&mut rt, QUIT_DISCARD_KEY);
    frames(&mut rt);
    assert_eq!(rt.take_shell_request(), Some(rune::Shell::Quit));
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Allow);
    rt.update(|s, _| s.finish_settings_writes());
    assert_eq!(file.text(), "", "it was let go of");
}

#[test]
fn an_answer_counts_for_the_restart_it_was_given_for() {
    let fx = create_fixture();
    let file = SettingsFile::new("[diff\n");
    // What comes after the restart that did not happen: a quit, another change, another
    // restart.
    for later in 0..3 {
        let mut rt = quit_window_runtime(start(&fx, &file));
        set_context(&mut rt, 9);
        assert_eq!(rt.request_quit(QuitReason::Update), QuitResponse::Defer);
        frames(&mut rt);
        click(&mut rt, QUIT_DISCARD_KEY);
        frames(&mut rt);
        assert_eq!(rt.take_shell_request(), Some(rune::Shell::Quit));
        assert_eq!(rt.state.quit_answer, Some(QuitReason::Update));
        rt.update(|_, tx| tx.cancel_quit());
        frames(&mut rt);
        let reason = match later {
            0 => QuitReason::User,
            1 => {
                set_context(&mut rt, 11);
                QuitReason::Update
            }
            _ => {
                rt.update(|s, _| s.updates.restart_called_off_for_tests());
                rt.update(|s, _| {
                    s.poll_updates();
                });
                QuitReason::Update
            }
        };
        assert_eq!(rt.request_quit(reason), QuitResponse::Defer, "{later}");
    }
}

#[test]
fn the_end_of_the_session_tries_once_more_and_overwrites_nobody() {
    let fx = create_fixture();
    let file = SettingsFile::new("[diff]\ncontext_lines = 5\n");
    let mut rt = quit_window_runtime(start(&fx, &file));
    writable(&file, false);
    set_context(&mut rt, 9);
    rt.update(|s, _| {
        s.change_setting(SettingId::IgnoreWhitespace, |c| {
            c.diff.ignore_whitespace = true;
        });
    });
    assert_eq!(rt.state.settings.failed.len(), 2);
    writable(&file, true);
    std::fs::write(&file.path, "[diff]\ncontext_lines = 12\n").unwrap();
    // The computer that shuts down is never held up.
    assert_eq!(rt.request_quit(QuitReason::SessionEnd), QuitResponse::Allow);
    rt.update(|s, _| s.finish_settings_writes());
    let saved = file.config().diff;
    assert_eq!(saved.context_lines, 12, "somebody else's");
    assert!(saved.ignore_whitespace);
}

#[test]
fn a_removed_server_is_named_in_the_question() {
    let fx = create_fixture();
    let file =
        SettingsFile::new("[mcp_servers.linear]\ntransport = \"stdio\"\ncommand = \"npx\"\n");
    writable(&file, false);
    let mut rt = quit_window_runtime(start(&fx, &file));
    let entry = RowRef::Entry(EntryTable::McpServers, "linear".into());
    rt.update(move |s, _| s.reset_setting_row(&entry));
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
    frames(&mut rt);
    let drawn = drawn_text(&rt);
    assert!(drawn.contains(": MCP server \"linear\""), "{drawn}");
    writable(&file, true);
}
