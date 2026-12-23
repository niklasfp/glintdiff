//! Settings: the login that is stored for an MCP server, when another server is typed in its
//! place. Nothing but the button that says so takes it away.

use super::settings::{SettingsFile, retype, show, start, window_at};
use super::*;
use crate::quit_ui::QUIT_DISCARD_KEY;
use crate::settings::SettingsSection;
use glintdiff_core::config::{GitHubBackend, McpServerConfig};
use glintdiff_core::provider_setup::{ProviderKind, SetupField};
use glintdiff_core::settings_changes::SettingId;
use rune::{QuitReason, QuitResponse};

const SERVER: &str = "settings-github-mcp-server";
const CHANGE: &str = "settings-github-mcp-server-change";
const KEEP: &str = "settings-github-mcp-server-keep";
const LINE: &str = "A new MCP server in Settings, which would remove the login of the old one";

const ADDRESS: &str = "[github]\nbackend = \"mcp\"\n\n# mine\n[mcp_servers.github]\n\
    transport = \"streamable_http\"\nurl = \"https://one.example.com/mcp\"\n\
    bearer_token_env = \"ONE_TOKEN\"\n\n[mcp_servers.github.headers]\nX-Key = \"secret of one\"\n";
const COMMAND: &str = "[github]\nbackend = \"mcp\"\n\n[mcp_servers.github]\n\
    transport = \"stdio\"\ncommand = \"docker\"\nargs = [\"run\", \"github-mcp\"]\n\
    env = { GITHUB_TOKEN = \"secret of the command\" }\n";

/// What is stored, what is typed in its place, and whose login that would remove.
const REMOVE_A_LOGIN: [(&str, &str, &str); 4] = [
    (ADDRESS, "https://two.example.com/mcp", "one.example.com"),
    (ADDRESS, "my-server", "one.example.com"),
    (COMMAND, "https://two.example.com/mcp", "docker"),
    (COMMAND, "other-program run github-mcp", "docker"),
];

fn type_server(rt: &mut Runtime<AppState>, text: &str) {
    retype(rt, &format!("{SERVER}-input"), text);
}

fn enter(rt: &mut Runtime<AppState>) {
    window_key(rt, Key::Enter, plain());
    settle(rt);
}

fn in_the_field(rt: &Runtime<AppState>) -> String {
    let id = SettingId::Provider(ProviderKind::GitHub, SetupField::McpServer);
    rt.state.settings.texts[&id].edit.text.clone()
}

/// The row still has what was typed, and asks about it. Nothing of it applies.
fn waits(rt: &Runtime<AppState>, file: &SettingsFile, stored: &str, typed: &str, of: &str) {
    assert_eq!(file.text(), stored, "{typed}");
    assert_eq!(rt.state.app_config, file.config(), "{typed}");
    assert_eq!(in_the_field(rt), typed);
    assert_eq!(
        text_of_key(rt, &format!("{SERVER}-login")),
        format!("! The login stored for {of} would be removed.")
    );
    let drawn = drawn_text(rt);
    for (key, label) in [
        (CHANGE, "Change and remove the login"),
        (KEEP, "Keep the old server"),
    ] {
        assert!(rt.find(key).is_some() && drawn.contains(label), "{drawn}");
    }
    assert!(!drawn.contains("secret of"), "{drawn}");
}

fn asks(rt: &Runtime<AppState>) -> bool {
    rt.find(&format!("{SERVER}-login")).is_some() || rt.find(CHANGE).is_some()
}

#[test]
fn a_server_that_would_remove_a_login_is_not_applied_by_typing_it() {
    let fx = create_fixture();
    type Leave = (&'static str, fn(&mut Runtime<AppState>));
    let ways: [Leave; 5] = [
        ("Enter, twice", |rt| {
            enter(rt);
            enter(rt);
        }),
        ("Escape out of the field", |rt| {
            window_key(rt, Key::Escape, plain());
            settle(rt);
        }),
        ("another field", |rt| {
            click_shown(rt, "settings-search-input");
        }),
        ("another page", |rt| {
            click_shown(rt, SettingsSection::Editor.key_id());
            show(rt, SettingsSection::Providers);
        }),
        ("out of Settings", |rt| {
            rt.update(|s, _| s.close_settings());
            settle(rt);
            let said = rt.state.status_message.clone().unwrap_or_default();
            assert!(said.contains("waits for your answer"), "{said}");
            show(rt, SettingsSection::Providers);
        }),
    ];
    let by_enter = REMOVE_A_LOGIN.map(|server| (ways[0], server));
    let other_ways = ways.into_iter().zip(REMOVE_A_LOGIN.into_iter().cycle());
    for ((way, leave), (stored, typed, of)) in by_enter.into_iter().chain(other_ways.skip(1)) {
        println!("{typed}: {way}");
        let file = SettingsFile::new(stored);
        let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
        type_server(&mut rt, typed);
        leave(&mut rt);
        waits(&rt, &file, stored, typed, of);
    }
}

#[test]
fn only_the_answer_changes_the_server_and_removes_the_login() {
    let fx = create_fixture();
    for (stored, typed, _) in REMOVE_A_LOGIN {
        for by_keyboard in [true, false] {
            let file = SettingsFile::new(stored);
            let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
            type_server(&mut rt, typed);
            if by_keyboard {
                enter(&mut rt);
                window_key(&mut rt, Key::Tab, plain());
                assert!(field_has_focus(&rt, CHANGE));
                enter(&mut rt);
            } else {
                click_shown(&mut rt, CHANGE);
            }
            assert!(!asks(&rt), "{typed}");
            assert!(field_has_focus(&rt, SERVER));
            assert_eq!(in_the_field(&rt), typed);
            for gone in ["ONE_TOKEN", "secret of", "one.example.com", "docker"] {
                assert!(!file.text().contains(gone), "{}", file.text());
            }
            let saved = file.config();
            assert_eq!(saved.mcp_servers.len(), 1);
            assert_eq!(rt.state.app_config, saved);
            assert_eq!(rt.state.settings.providers.github.mcp_token, "");
            assert!(rt.state.settings.failed.is_empty());

            // A token that is entered afterwards is for the new one.
            if typed.starts_with("https") {
                retype(&mut rt, "settings-github-mcp-token-input", "TWO_TOKEN");
                enter(&mut rt);
                let expected = McpServerConfig::StreamableHttp {
                    url: typed.to_string(),
                    bearer_token_env: Some("TWO_TOKEN".into()),
                    headers: Default::default(),
                };
                assert_eq!(file.config().mcp_servers["github"], expected);
            }
        }
    }
}

#[test]
fn the_old_server_is_kept_by_its_button_and_by_typing_it_again() {
    let fx = create_fixture();
    for (stored, typed, _) in REMOVE_A_LOGIN {
        let old = if stored == ADDRESS {
            "https://one.example.com/mcp"
        } else {
            "docker run github-mcp"
        };
        for by_button in [true, false] {
            let file = SettingsFile::new(stored);
            let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
            type_server(&mut rt, typed);
            enter(&mut rt);
            if by_button {
                click_shown(&mut rt, KEEP);
                assert!(field_has_focus(&rt, SERVER));
            } else {
                type_server(&mut rt, old);
                enter(&mut rt);
            }
            assert!(!asks(&rt), "{typed}");
            assert_eq!(in_the_field(&rt), old);
            assert_eq!(file.text(), stored);
            assert_eq!(rt.state.app_config, file.config());
        }
    }
}

#[test]
fn a_change_that_removes_no_login_applies_at_once() {
    let fx = create_fixture();
    let no_login = COMMAND.replace("env = { GITHUB_TOKEN = \"secret of the command\" }\n", "");
    for (stored, typed, saved) in [
        (
            ADDRESS,
            "https://one.example.com/v2",
            ADDRESS.replace("one.example.com/mcp", "one.example.com/v2"),
        ),
        (
            COMMAND,
            "docker run --read-only",
            COMMAND.replace("\"github-mcp\"", "\"--read-only\""),
        ),
        (
            &no_login,
            "podman run github-mcp",
            no_login.replace("docker", "podman"),
        ),
    ] {
        let file = SettingsFile::new(stored);
        let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
        type_server(&mut rt, typed);
        rt.frame(1.0 / 60.0);
        assert!(!asks(&rt), "{typed}");
        enter(&mut rt);
        assert_eq!(file.text(), saved);
        assert!(!asks(&rt), "{typed}");
    }
}

#[test]
fn a_server_that_waits_stays_when_another_way_to_connect_is_chosen() {
    let fx = create_fixture();
    let file = SettingsFile::new(COMMAND);
    let servers = file.config().mcp_servers;
    let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
    let typed = "https://two.example.com/mcp";
    type_server(&mut rt, typed);
    enter(&mut rt);
    click_shown(&mut rt, "settings-github-method-choice/segment0");
    show(&mut rt, SettingsSection::Editor);
    assert_eq!(file.config().github.backend, GitHubBackend::GhCliOrRest);
    assert_eq!(file.config().mcp_servers, servers);
    show(&mut rt, SettingsSection::Providers);
    click_shown(&mut rt, "settings-github-method-choice/segment1");
    assert_eq!(file.config().mcp_servers, servers);
    assert_eq!(in_the_field(&rt), typed);
    assert!(asks(&rt));
}

#[test]
fn a_quit_names_a_server_that_waits_and_never_applies_it() {
    let fx = create_fixture();
    for (stored, typed, of) in REMOVE_A_LOGIN {
        let file = SettingsFile::new(stored);
        let mut rt = quit_window_runtime(start(&fx, &file));
        show(&mut rt, SettingsSection::Providers);
        type_server(&mut rt, typed);
        for _ in 0..2 {
            assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
            frames(&mut rt);
            let drawn = drawn_text(&rt);
            assert!(drawn.contains(LINE), "{drawn}");
            assert!(!drawn.contains("What you typed in Settings"), "{drawn}");
            window_key(&mut rt, Key::Escape, plain());
            settle(&mut rt);
            waits(&rt, &file, stored, typed, of);
        }
        assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Defer);
        frames(&mut rt);
        click(&mut rt, QUIT_DISCARD_KEY);
        frames(&mut rt);
        assert_eq!(rt.take_shell_request(), Some(rune::Shell::Quit));
        assert_eq!(rt.request_quit(QuitReason::User), QuitResponse::Allow);
        rt.update(|s, _| s.finish_settings_writes());
        assert_eq!(file.text(), stored);
    }
}

#[test]
fn a_shutdown_drops_a_server_that_waits() {
    let fx = create_fixture();
    for (stored, typed, _) in REMOVE_A_LOGIN {
        let file = SettingsFile::new(stored);
        let mut rt = quit_window_runtime(start(&fx, &file));
        show(&mut rt, SettingsSection::Providers);
        type_server(&mut rt, typed);
        assert_eq!(rt.request_quit(QuitReason::SessionEnd), QuitResponse::Allow);
        rt.update(|s, _| s.finish_settings_writes());
        assert_eq!(file.text(), stored);
    }
}
