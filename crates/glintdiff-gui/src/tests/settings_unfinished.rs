//! Settings: a choice that is not filled in yet, what one press took away, and what a quit makes
//! of all that. What could not be written is in `settings_unsaved.rs`.

use std::time::{Duration, Instant};

use super::settings::{SettingsFile, retype, show, start, window_at};
use super::*;
use crate::quit_ui::{QUIT_DIALOG_KEY, QUIT_DISCARD_KEY};
use crate::settings::SettingsSection;
use glintdiff_core::assistant_setup::{AssistantField, short_choices};
use glintdiff_core::config::{
    ACP_AGENT_PRESETS, AppConfig, AssistantBackend, AtlassianBackend, GitHubBackend,
    McpServerConfig,
};
use glintdiff_core::config_paths::ConfigPaths;
use glintdiff_core::provider_setup::ConnectionMethod;
use glintdiff_core::settings_changes::SettingId;
use rune::{QuitReason, QuitResponse};

const BACKEND: &str = "settings-assistant-backend";
const AGENT: &str = "settings-assistant-acp-agent";
const COMMAND: &str = "settings-assistant-acp-command";
const OPEN_AGENT: &str = "settings-assistant-open-agent";
const UNDO: &str = "settings-undo";
const ACP: usize = 4;

fn enter(rt: &mut Runtime<AppState>) {
    window_key(rt, Key::Enter, plain());
    settle(rt);
}

fn type_and_enter(rt: &mut Runtime<AppState>, row: &str, text: &str) {
    retype(rt, &format!("{row}-input"), text);
    enter(rt);
}

fn is_chosen(rt: &Runtime<AppState>, choice: &str, at: usize) -> bool {
    let (_, _, states) = accessible(rt, &format!("{choice}-choice-{at}"));
    states.iter().any(|state| state == "checked")
}

/// The lock another GlintDiff holds while it writes the file.
fn hold_lock(file: &SettingsFile) -> std::fs::File {
    let lock = std::fs::File::create(file.path.with_file_name(".config.toml.lock")).unwrap();
    lock.lock().unwrap();
    lock
}

/// Frames until `done`, for what a thread of the window is at.
fn frames_until(rt: &mut Runtime<AppState>, what: &str, done: impl Fn(&AppState) -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !done(&rt.state) {
        assert!(Instant::now() < until, "never: {what}");
        std::thread::sleep(Duration::from_millis(5));
        rt.frame(1.0 / 60.0);
    }
    frames(rt);
}

// ----- An agent that is being chosen -----------------------------------------------------------

#[test]
fn acp_can_be_chosen_from_every_other_assistant_by_mouse_and_by_keyboard() {
    let fx = create_fixture();
    for (at, name, in_use) in [
        (0, "off", "The assistant stays off until then."),
        (1, "claude_code", "Claude Code stays in use until then."),
        (2, "anthropic", "Anthropic stays in use until then."),
        (3, "openai", "OpenAI stays in use until then."),
    ] {
        for keyboard in [false, true] {
            let text = if at == 0 {
                String::new()
            } else {
                format!("[assistant]\nbackend = \"{name}\"\n")
            };
            let file = SettingsFile::new(&text);
            let mut rt = window_at(start(&fx, &file), SettingsSection::Assistant);
            let old = rt.state.app_config.assistant.backend;
            if keyboard {
                rt.update(move |_, tx| tx.focus(format!("{BACKEND}-choice-{at}"), true));
                settle(&mut rt);
                for step in at..ACP {
                    window_key(&mut rt, Key::Right, plain());
                    assert_eq!(rt.state.app_config.assistant.backend, old, "{step}");
                    settle(&mut rt);
                    assert_eq!(
                        rt.state.app_config.assistant.backend, old,
                        "{step}, settled"
                    );
                }
                enter(&mut rt);
            } else {
                click_shown(&mut rt, &format!("{BACKEND}-choice-{ACP}"));
            }
            // The choice shows and asks for an agent. The one before still answers.
            assert!(rt.find(AGENT).is_some() && rt.find(COMMAND).is_some());
            assert!(is_chosen(&rt, BACKEND, ACP), "{name}");
            assert!(rt.find(&format!("{BACKEND}-refused")).is_none());
            assert!(rt.find(&format!("{COMMAND}-refused")).is_none());
            let note = text_of_key(&rt, OPEN_AGENT);
            assert!(note.contains(in_use), "{note}");
            assert_eq!(rt.state.app_config.assistant.backend, old);
            assert_eq!(file.text(), text);

            // Leaving Settings keeps it, and a known agent applies both.
            rt.update(|s, _| s.close_settings());
            settle(&mut rt);
            show(&mut rt, SettingsSection::Assistant);
            if keyboard {
                rt.update(|_, tx| tx.focus(format!("{AGENT}-choice-1"), true));
                settle(&mut rt);
                enter(&mut rt);
            } else {
                click_shown(&mut rt, &format!("{AGENT}-choice-1"));
            }
            let saved = file.config().assistant;
            assert_eq!(saved.backend, AssistantBackend::Acp, "{name}");
            assert_eq!(saved.acp.command, ACP_AGENT_PRESETS[1].command);
            assert_eq!(rt.state.app_config.assistant, saved);
            assert!(rt.find(OPEN_AGENT).is_none());
            assert!(rt.find(UNDO).is_none());
        }
    }
}

#[test]
fn a_typed_command_applies_the_agent_and_another_assistant_drops_the_choice() {
    let fx = create_fixture();
    let file = SettingsFile::new("[assistant]\nbackend = \"claude_code\"\n");
    let mut rt = window_at(start(&fx, &file), SettingsSection::Assistant);
    click_shown(&mut rt, &format!("{BACKEND}-choice-{ACP}"));
    // Another row applies meanwhile, with the assistant that is in use.
    click_shown(&mut rt, "settings-assistant-persist-history-control");
    let saved = file.config().assistant;
    assert_eq!(saved.backend, AssistantBackend::ClaudeCode);
    assert!(!saved.persist_history);
    assert!(is_chosen(&rt, BACKEND, ACP));

    click_shown(&mut rt, &format!("{BACKEND}-choice-0"));
    assert!(rt.find(AGENT).is_none() && rt.find(OPEN_AGENT).is_none());
    assert_eq!(file.config().assistant.backend, AssistantBackend::Off);

    click_shown(&mut rt, &format!("{BACKEND}-choice-{ACP}"));
    type_and_enter(&mut rt, COMMAND, "my-agent --acp");
    let saved = file.config().assistant;
    assert_eq!(saved.backend, AssistantBackend::Acp);
    assert_eq!(saved.acp.command, "my-agent --acp");
    assert!(rt.find(OPEN_AGENT).is_none());
}

#[test]
fn custom_and_reset_open_the_choice_of_the_agent_again() {
    let fx = create_fixture();
    let text = "[assistant]\nbackend = \"acp\"\n\n[assistant.acp]\ncommand = \"opencode acp\"\n";
    let custom = short_choices(AssistantField::AcpAgent).len() - 1;
    for press in [
        format!("{AGENT}-choice-{custom}"),
        format!("{AGENT}-reset"),
        format!("{COMMAND}-reset"),
    ] {
        let file = SettingsFile::new(text);
        let mut rt = window_at(start(&fx, &file), SettingsSection::Assistant);
        click_shown(&mut rt, &press);
        assert!(rt.find(&format!("{AGENT}-refused")).is_none(), "{press}");
        assert!(rt.find(&format!("{COMMAND}-refused")).is_none(), "{press}");
        assert!(is_chosen(&rt, AGENT, custom), "{press}");
        let note = text_of_key(&rt, OPEN_AGENT);
        assert!(
            note.contains("“opencode” stays in use until then."),
            "{note}"
        );
        assert_eq!(file.text(), text, "{press}");

        // Another app writes something else: what is being chosen stays.
        std::fs::write(&file.path, format!("{text}\n[diff]\ncontext_lines = 9\n")).unwrap();
        rt.update(|s, _| s.close_settings());
        show(&mut rt, SettingsSection::Assistant);
        assert_eq!(rt.state.app_config.diff.context_lines, 9);
        assert!(rt.find(OPEN_AGENT).is_some(), "{press}");

        type_and_enter(&mut rt, COMMAND, "my-agent --acp");
        assert_eq!(file.config().assistant.acp.command, "my-agent --acp");
        assert!(rt.find(OPEN_AGENT).is_none());
    }

    // **Reset** on the backend, and **Reset these**, end the choice too.
    for whole_page in [false, true] {
        let file = SettingsFile::new(text);
        let mut rt = window_at(start(&fx, &file), SettingsSection::Assistant);
        click_shown(&mut rt, &format!("{AGENT}-choice-{custom}"));
        if whole_page {
            click_shown(&mut rt, "settings-reset-section-btn");
            click(&mut rt, "settings-reset-confirm");
            settle(&mut rt);
        } else {
            click_shown(&mut rt, &format!("{BACKEND}-reset"));
        }
        assert!(rt.find(OPEN_AGENT).is_none() && rt.find(AGENT).is_none());
        assert_eq!(file.config().assistant.backend, AssistantBackend::Off);
    }
}

#[test]
fn an_agent_in_use_does_not_lose_its_command_to_an_empty_text() {
    let fx = create_fixture();
    let text = "[assistant]\nbackend = \"acp\"\n\n[assistant.acp]\ncommand = \"opencode acp\"\n";
    let file = SettingsFile::new(text);
    let mut rt = window_at(start(&fx, &file), SettingsSection::Assistant);
    type_and_enter(&mut rt, COMMAND, "");
    let refused = text_of_key(&rt, &format!("{COMMAND}-refused"));
    assert!(refused.contains("cannot be empty"), "{refused}");
    assert_eq!(rt.state.app_config.assistant.acp.command, "opencode acp");
    assert_eq!(file.text(), text);
}

// ----- A connection that is not filled in ------------------------------------------------------

#[test]
fn a_server_stays_in_the_file_when_another_way_to_connect_is_chosen() {
    let fx = create_fixture();
    let old = "[github]\nbackend = \"mcp\"\n\n# my server\n[mcp_servers.github]\n\
               transport = \"stdio\"\ncommand = \"old-server\"\nargs = [\"stdio\"]\n";
    for text in ["", old] {
        let file = SettingsFile::new(text);
        let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
        if text.is_empty() {
            click_shown(&mut rt, "settings-github-method-choice/segment1");
        }
        type_and_enter(&mut rt, "settings-github-mcp-server", "new-server --all");
        let with_server = file.config().mcp_servers;
        assert_eq!(
            with_server["github"],
            McpServerConfig::Stdio {
                command: "new-server".into(),
                args: vec!["--all".into()],
                env: Default::default(),
            }
        );
        click_shown(&mut rt, "settings-github-method-choice/segment0");
        assert_eq!(file.config().github.backend, GitHubBackend::GhCliOrRest);
        assert_eq!(file.config().mcp_servers, with_server, "{}", file.text());
        click_shown(&mut rt, "settings-github-method-choice/segment1");
        assert_eq!(file.config().github.backend, GitHubBackend::Mcp);
        assert_eq!(file.config().mcp_servers, with_server);
    }
}

const SERVER: &str = "settings-github-mcp-server";
const SERVER_LOGIN: &str = "[github]\nbackend = \"mcp\"\n\n# mine\n[mcp_servers.github]\n\
    transport = \"streamable_http\"\nurl = \"https://one.example.com/mcp\"\n\
    bearer_token_env = \"ONE_TOKEN\"\n\n[mcp_servers.github.headers]\nX-Key = \"secret of one\"\n";

#[test]
fn another_address_gets_no_login_and_undo_brings_both_back() {
    let fx = create_fixture();
    let file = SettingsFile::new(SERVER_LOGIN);
    let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
    let before = file.config();
    type_and_enter(&mut rt, SERVER, "https://two.example.com/mcp");
    let said = text_of_key(&rt, &format!("{SERVER}-notice"));
    assert_eq!(
        said,
        "✓ The headers and the token for one.example.com were removed."
    );
    for gone in ["one.example.com", "ONE_TOKEN", "secret of one"] {
        assert!(!file.text().contains(gone), "{}", file.text());
    }
    assert_eq!(rt.state.app_config, file.config());
    assert_eq!(rt.state.settings.providers.github.mcp_token, "");
    assert!(!drawn_text(&rt).contains("ONE_TOKEN"));

    click_shown(&mut rt, UNDO);
    assert_eq!(file.config(), before);
    let form = &rt.state.settings.providers.github;
    assert_eq!(form.mcp_server, "https://one.example.com/mcp");
    assert_eq!(form.mcp_token, "ONE_TOKEN");
    assert!(rt.find(UNDO).is_none());
    assert!(field_has_focus(&rt, SERVER));

    // A token that is entered after the address is for that address.
    type_and_enter(&mut rt, SERVER, "https://two.example.com/mcp");
    type_and_enter(&mut rt, "settings-github-mcp-token", "TWO_TOKEN");
    let McpServerConfig::StreamableHttp {
        url,
        bearer_token_env,
        headers,
    } = file.config().mcp_servers["github"].clone()
    else {
        panic!("{}", file.text());
    };
    assert_eq!(url, "https://two.example.com/mcp");
    assert_eq!(bearer_token_env.as_deref(), Some("TWO_TOKEN"));
    assert!(headers.is_empty());
}

#[test]
fn another_path_of_the_same_address_keeps_the_login() {
    let fx = create_fixture();
    let file = SettingsFile::new(SERVER_LOGIN);
    let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
    type_and_enter(&mut rt, SERVER, "https://one.example.com/v2");
    assert_eq!(
        file.text(),
        SERVER_LOGIN.replace("one.example.com/mcp", "one.example.com/v2")
    );
    assert!(rt.find(&format!("{SERVER}-notice")).is_none());
    assert!(rt.find(UNDO).is_none());
}

/// Leaving the page applies what is typed: what that took out is still said, and can be undone.
#[test]
fn a_login_removed_by_leaving_the_page_can_be_brought_back() {
    let fx = create_fixture();
    for closes in [false, true] {
        let file = SettingsFile::new(SERVER_LOGIN);
        let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
        let before = file.config();
        retype(
            &mut rt,
            &format!("{SERVER}-input"),
            "https://two.example.com",
        );
        if closes {
            rt.update(|s, _| s.close_settings());
            settle(&mut rt);
        } else {
            click_shown(&mut rt, SettingsSection::Editor.key_id());
        }
        assert_ne!(file.config(), before);
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some("The headers and the token for one.example.com were removed.")
        );
        show(&mut rt, SettingsSection::Providers);
        click_shown(&mut rt, UNDO);
        assert_eq!(file.config(), before);
        assert_eq!(rt.state.status_message, None);
    }
}

/// Jira over REST, with an email and without the address it needs.
fn begin_jira(rt: &mut Runtime<AppState>) {
    show(rt, SettingsSection::Providers);
    click_shown(rt, "settings-atlassian-method-choice/segment2");
    type_and_enter(rt, "settings-atlassian-email", "dev@example.com");
    assert!(rt.find("settings-atlassian-problem").is_some());
}

#[test]
fn an_unfinished_connection_outlasts_what_another_app_changes() {
    let fx = create_fixture();
    let file = SettingsFile::new("[ui]\ntheme = \"nord\"\n");
    let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
    begin_jira(&mut rt);
    let theirs = format!(
        "{}\n[mcp_servers.linear]\ntransport = \"stdio\"\ncommand = \"linear\"\n\n\
         [atlassian]\ntoken_env = \"THEIR_TOKEN\"\n",
        file.text()
    );
    std::fs::write(&file.path, theirs).unwrap();
    type_and_enter(&mut rt, "settings-github-host", "git.example.com");
    assert_eq!(rt.state.app_config.mcp_servers.len(), 1, "it was read");
    let form = &rt.state.settings.providers.atlassian;
    assert_eq!(form.method, ConnectionMethod::JiraRest);
    assert_eq!(form.email, "dev@example.com");
    assert_eq!(form.token, "THEIR_TOKEN", "a field nobody typed in follows");

    type_and_enter(
        &mut rt,
        "settings-atlassian-base-url",
        "https://acme.example.com",
    );
    let saved = file.config().atlassian;
    assert_eq!(saved.backend, AtlassianBackend::Rest);
    assert_eq!(saved.email.as_deref(), Some("dev@example.com"));
    assert_eq!(saved.token_env.as_deref(), Some("THEIR_TOKEN"));
}

#[test]
fn a_quit_asks_about_what_is_not_filled_in() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = quit_window_runtime(start(&fx, &file));
    begin_jira(&mut rt);
    show(&mut rt, SettingsSection::Assistant);
    click_shown(&mut rt, &format!("{BACKEND}-choice-{ACP}"));
    rt.update(|s, _| s.close_settings());
    settle(&mut rt);

    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
    frames(&mut rt);
    let drawn = drawn_text(&rt);
    for line in [
        "A connection in Settings that is not filled in",
        "An assistant in Settings that is not filled in",
    ] {
        assert!(drawn.contains(line), "{drawn}");
    }
    // Keeping them keeps them.
    window_key(&mut rt, Key::Escape, plain());
    frames(&mut rt);
    assert_eq!(
        rt.state.settings.providers.atlassian.email,
        "dev@example.com"
    );

    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
    frames(&mut rt);
    click(&mut rt, QUIT_DISCARD_KEY);
    frames(&mut rt);
    assert_eq!(rt.take_shell_request(), Some(rune::Shell::Quit));
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Allow);
    assert!(!file.path.exists());
}

#[test]
fn a_key_in_the_file_is_named_on_its_own_row_and_stops_no_other() {
    let fx = create_fixture();
    let raw = "ghp_0123456789abcdefghij0123456789abcdef";
    let file = SettingsFile::new(&format!(
        "[github]\nhost = \"git.example.com\"\ntoken_env = \"{raw}\"\n"
    ));
    let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
    type_and_enter(&mut rt, "settings-github-host", "github.example.com");
    assert!(rt.find("settings-github-host-refused").is_none());
    assert_eq!(
        file.config().github.host.as_deref(),
        Some("github.example.com")
    );
    let said = text_of_key(&rt, "settings-github-token-raw");
    assert!(said.contains("Raw keys are not accepted"), "{said}");
    assert!(!said.contains("ghp_"));

    // Another one is still refused, and one that names a variable ends it.
    type_and_enter(
        &mut rt,
        "settings-github-token",
        "ghp_another0123456789abcdefghij0123456789",
    );
    assert!(rt.find("settings-github-token-refused").is_some());
    assert!(file.text().contains(raw));
    type_and_enter(&mut rt, "settings-github-token", "MY_TOKEN");
    assert!(rt.find("settings-github-token-raw").is_none());
    assert_eq!(file.config().github.token_env.as_deref(), Some("MY_TOKEN"));
}

// ----- A file with something odd about it -------------------------------------------------------

#[test]
fn a_byte_order_mark_in_front_of_the_views_is_no_problem() {
    let fx = create_fixture();
    let file = SettingsFile::new(
        "\u{feff}[[review_queue.views]]\nname = \"A\"\nquery = \"author:@me\"\n\n\
         [[review_queue.views]]\nname = \"B\"\nquery = \"is:draft\"\n",
    );
    let mut rt = window_at(start(&fx, &file), SettingsSection::QueueViews);
    click_shown(&mut rt, "settings-view-0-remove");
    assert!(rt.state.settings.failed.is_empty());
    assert_eq!(
        file.text(),
        "\u{feff}[[review_queue.views]]\nname = \"B\"\nquery = \"is:draft\"\n"
    );
    show(&mut rt, SettingsSection::Diff);
    click_shown(&mut rt, "settings-diff-ws-control");
    assert!(file.config().diff.ignore_whitespace);
}

#[cfg(unix)]
#[test]
fn settings_that_could_not_be_moved_are_read_where_they_were_at_the_next_start() {
    use std::os::unix::fs::PermissionsExt;

    let old_text = "[diff]\ncontext_lines = 7\n";
    let (home, old, paths) = super::settings::mac_home(old_text);
    std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o600)).unwrap();
    let in_the_way = home.path().join(".config");
    std::fs::write(&in_the_way, "in the way").unwrap();
    let fx = create_fixture();
    let open = || AppState::from_config_at(fx.config.clone(), &paths, false);
    let mut rt = window_at(open(), SettingsSection::Diff);
    click_shown(&mut rt, "settings-diff-ws-control");
    assert!(rt.find("settings-diff-ws-failed").is_some());
    drop(rt);

    let next = open();
    assert_eq!(next.app_config.diff.context_lines, 7);
    assert!(!next.app_config.diff.ignore_whitespace);
    assert_eq!(std::fs::read_to_string(&old).unwrap(), old_text);

    // With the way clear they move, and are readable by nobody else.
    std::fs::remove_file(&in_the_way).unwrap();
    let mut rt = window_at(next, SettingsSection::Diff);
    click_shown(&mut rt, "settings-diff-ws-control");
    let new_file = home.path().join(".config/glintdiff/config.toml");
    assert!(
        AppConfig::load_from(&new_file)
            .unwrap()
            .diff
            .ignore_whitespace
    );
    let mode = std::fs::metadata(&new_file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(open().app_config, rt.state.app_config);
}

// ----- Quitting --------------------------------------------------------------------------------

#[test]
fn a_quit_waits_for_a_write_without_holding_up_the_window() {
    let fx = create_fixture();
    let file = SettingsFile::new("[diff]\ncontext_lines = 5\n");
    let mut rt = quit_window_runtime(start(&fx, &file).load_in_background());
    let lock = hold_lock(&file);
    rt.update(|s, _| {
        s.change_setting(SettingId::ContextLines, |c| c.diff.context_lines = 9);
    });
    let asked = Instant::now();
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
    frames(&mut rt);
    assert!(
        asked.elapsed() < Duration::from_secs(2),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Saving the settings before GlintDiff closes…")
    );
    assert!(rt.find(QUIT_DIALOG_KEY).is_none());
    assert_eq!(rt.take_shell_request(), None);

    drop(lock);
    frames_until(&mut rt, "the write is answered", |s| {
        !s.settings.writes.is_writing()
    });
    assert_eq!(rt.take_shell_request(), Some(rune::Shell::Quit));
    assert_eq!(file.config().diff.context_lines, 9);
}

#[test]
fn a_quit_that_applies_an_address_asks_about_the_login_that_went_with_it() {
    let line = "The login of an MCP server whose address you just changed";
    let fx = create_fixture();
    for keep in [true, false] {
        let file = SettingsFile::new(SERVER_LOGIN);
        let mut rt = quit_window_runtime(start(&fx, &file));
        show(&mut rt, SettingsSection::Providers);
        let before = file.config();
        retype(
            &mut rt,
            &format!("{SERVER}-input"),
            "https://two.example.com/mcp",
        );
        assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
        frames(&mut rt);
        assert!(drawn_text(&rt).contains(line), "{}", drawn_text(&rt));
        assert_eq!(rt.take_shell_request(), None);
        if keep {
            press(&mut rt, Key::Escape, plain());
            frames(&mut rt);
            assert!(rt.find(QUIT_DIALOG_KEY).is_none());
            click_shown(&mut rt, UNDO);
            assert_eq!(file.config(), before);
            // There is nothing to ask about any more.
            assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Allow);
        } else {
            click(&mut rt, QUIT_DISCARD_KEY);
            frames(&mut rt);
            assert_eq!(rt.take_shell_request(), Some(rune::Shell::Quit));
            assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Allow);
            assert!(file.text().contains("two.example.com"));
            assert!(!file.text().contains("one.example.com"));
        }
    }
}

#[test]
fn a_quit_does_not_ask_about_a_login_whose_removal_was_shown_or_that_stays() {
    let fx = create_fixture();
    for (address, applied_before) in [
        ("https://two.example.com/mcp", true),
        ("https://one.example.com/other", false),
    ] {
        let file = SettingsFile::new(SERVER_LOGIN);
        let mut rt = quit_window_runtime(start(&fx, &file));
        show(&mut rt, SettingsSection::Providers);
        retype(&mut rt, &format!("{SERVER}-input"), address);
        if applied_before {
            enter(&mut rt);
            assert!(rt.find(UNDO).is_some());
        }
        assert_eq!(
            rt.request_quit(QuitReason::User),
            QuitResponse::Allow,
            "{address}"
        );
        assert!(file.text().contains(address), "{address}");
    }
}

#[test]
fn a_second_quit_does_not_wait_for_a_write_that_hangs() {
    let fx = create_fixture();
    let file = SettingsFile::new("[diff]\ncontext_lines = 5\n");
    let mut rt = quit_window_runtime(start(&fx, &file).load_in_background());
    let _lock = hold_lock(&file);
    rt.update(|s, _| {
        s.change_setting(SettingId::ContextLines, |c| c.diff.context_lines = 9);
    });
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
    frames(&mut rt);
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
    frames(&mut rt);
    assert!(drawn_text(&rt).contains("A change in Settings that is still being saved"));
    click(&mut rt, QUIT_DISCARD_KEY);
    frames(&mut rt);
    assert_eq!(rt.take_shell_request(), Some(rune::Shell::Quit));
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Allow);
    let asked = Instant::now();
    rt.update(|s, _| s.finish_settings_writes());
    assert!(
        asked.elapsed() < Duration::from_secs(3),
        "{:?}",
        asked.elapsed()
    );
}

// ----- Undo ------------------------------------------------------------------------------------

#[test]
fn an_entry_that_was_removed_comes_back_with_undo() {
    let fx = create_fixture();
    let text = "[mcp_servers.linear]\ntransport = \"stdio\"\ncommand = \"npx\"\n\
                args = [\"-y\", \"linear\"]\nenv = { LINEAR_KEY = \"x\" }\n";
    let row = "settings-entry-mcp-server-linear";
    for filtered in [false, true] {
        let file = SettingsFile::new(text);
        let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
        rt.update(|s, _| s.settings.modified_only = filtered);
        let before = file.config();
        click_shown(&mut rt, &format!("{row}-reset"));
        assert!(rt.find(row).is_none());
        assert!(!file.text().contains("linear"));
        assert!(
            text_of_key(&rt, "settings-entries-notice").contains("Removed MCP server \"linear\"")
        );
        assert!(field_has_focus(&rt, UNDO));
        enter(&mut rt);
        assert_eq!(file.config(), before);
        assert!(rt.find(row).is_some());
        assert!(rt.find(UNDO).is_none());
        assert!(field_has_focus(&rt, &format!("{row}-reset")));
    }
}

#[test]
fn a_known_agent_in_place_of_a_command_of_one_s_own_can_be_undone() {
    let fx = create_fixture();
    let file = SettingsFile::new(
        "[assistant]\nbackend = \"acp\"\n\n[assistant.acp]\ncommand = \"my-agent --flag one\"\n",
    );
    let mut rt = window_at(start(&fx, &file), SettingsSection::Assistant);
    click_shown(&mut rt, &format!("{AGENT}-choice-1"));
    assert_eq!(
        file.config().assistant.acp.command,
        ACP_AGENT_PRESETS[1].command
    );
    assert!(text_of_key(&rt, "settings-assistant-agent-notice").contains("“my-agent”"));
    // From one known agent to the next nothing of anybody's own is lost.
    click_shown(&mut rt, UNDO);
    assert_eq!(file.config().assistant.acp.command, "my-agent --flag one");
    click_shown(&mut rt, &format!("{AGENT}-choice-1"));
    click_shown(&mut rt, &format!("{AGENT}-choice-2"));
    assert!(rt.find(UNDO).is_none());

    // Chosen by way of **Reset**, too.
    let file = SettingsFile::new(
        "[assistant]\nbackend = \"acp\"\n\n[assistant.acp]\ncommand = \"my-agent --flag one\"\n",
    );
    let mut rt = window_at(start(&fx, &file), SettingsSection::Assistant);
    click_shown(&mut rt, &format!("{COMMAND}-reset"));
    click_shown(&mut rt, &format!("{AGENT}-choice-1"));
    click_shown(&mut rt, UNDO);
    assert_eq!(file.config().assistant.acp.command, "my-agent --flag one");
}

#[test]
fn a_state_without_a_settings_file_quits_without_a_question() {
    let fx = create_fixture();
    let mut rt = quit_window_runtime(AppState::from_config(fx.config.clone(), false));
    assert_eq!(rt.state.config_paths, ConfigPaths::default());
    assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Allow);
}
