//! Settings: a change that is in use and not in `config.toml`, because it could not be written.
//! What its row says, what the reader can do about it, and what is asked before the window
//! closes.

use super::settings::{SettingsFile, retype, show, start, window_at};
use super::*;
use crate::quit_ui::QUIT_DISCARD_KEY;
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
    click_shown(&mut rt, UNDO);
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
