//! General: update checks, what is kept on this machine, and where the settings are.

use glintdiff_core::config::{UpdateChannel, UpdateCheckMode};
use glintdiff_core::settings_changes::SettingId;
use glintdiff_core::updates::{UpdateStatus, privacy_note};
use rune::{El, Tx, row};

use super::page::{Cx, Group, Line, Row, Tone, button, choice, main_button, switch_row};
use crate::AppState;

const RECENT_WORDS: &str =
    "workspace window remember recent repositories start page open recent list history privacy";
const TERMINAL_MOUSE_WORDS: &str =
    "workspace terminal tui mouse click scroll wheel select text capture";
const CHECK_WORDS: &str =
    "updates update check manual automatic auto startup network privacy signed release";
const CHANNEL_WORDS: &str = "updates update channel stable prerelease alpha beta rc release";
const NOW_WORDS: &str = "updates update check now version download restart release";
const ABOUT_WORDS: &str = "about version commit credits licence diagnostics";
const FILE_WORDS: &str = "settings file config.toml path folder where configuration";

pub(super) fn groups<'a>(_: &Cx<'a>) -> Vec<Group<'a>> {
    vec![
        Group::new(
            "Updates",
            vec![
                Row::setting(
                    SettingId::UpdatesCheck,
                    "Update checks",
                    CHECK_WORDS,
                    check_mode,
                ),
                Row::setting(
                    SettingId::UpdatesChannel,
                    "Release channel",
                    CHANNEL_WORDS,
                    channel,
                ),
                Row::extra(NOW_WORDS, check_now),
            ],
        ),
        Group::new(
            "On this machine",
            vec![
                switch_row(
                    SettingId::RememberRecent,
                    "settings-toggle-recent",
                    "Remember recent repositories",
                    "For Home and Open Recent. Turning it off deletes the list.",
                    RECENT_WORDS,
                    |c| c.ui.remember_recent_repositories,
                    |c, on| c.ui.remember_recent_repositories = on,
                ),
                switch_row(
                    SettingId::TerminalMouse,
                    "settings-toggle-terminal-mouse",
                    "Mouse in the terminal app",
                    "Click and scroll in glintdiff in a terminal. Off leaves the mouse to the \
                     terminal. It reads this when it starts.",
                    TERMINAL_MOUSE_WORDS,
                    |c| c.ui.terminal_mouse,
                    |c, on| c.ui.terminal_mouse = on,
                ),
            ],
        ),
        Group::new(
            "About",
            vec![
                Row::extra(
                    format!("{ABOUT_WORDS} GlintDiff {}", glintdiff_core::APP_VERSION),
                    about,
                ),
                Row::extra(FILE_WORDS, settings_file),
            ],
        ),
    ]
}

fn check_mode(cx: &Cx<'_>) -> El {
    let mode = cx.config().updates.check;
    let (control, width) = choice(
        cx,
        "settings-updates-check-choice",
        "Update checks",
        &["Manual", "Automatic"],
        Some(usize::from(mode == UpdateCheckMode::Auto)),
        |st, at| {
            st.change_setting(SettingId::UpdatesCheck, |c| {
                c.updates.check = if at == 1 {
                    UpdateCheckMode::Auto
                } else {
                    UpdateCheckMode::Manual
                };
            });
        },
    );
    Line::new("settings-updates-check", "Update checks")
        .about(privacy_note(mode))
        .of(SettingId::UpdatesCheck)
        .control(control, width)
        .draw(cx)
}

fn channel(cx: &Cx<'_>) -> El {
    let channel = cx.config().updates.channel;
    let (control, width) = choice(
        cx,
        "settings-updates-channel-choice",
        "Release channel",
        &["Stable", "Prerelease"],
        Some(usize::from(channel == UpdateChannel::Prerelease)),
        |st, at| {
            st.change_setting(SettingId::UpdatesChannel, |c| {
                c.updates.channel = if at == 1 {
                    UpdateChannel::Prerelease
                } else {
                    UpdateChannel::Stable
                };
            });
        },
    );
    Line::new("settings-updates-channel", "Release channel")
        .about("Stable releases only, or alpha, beta and rc releases as well.")
        .of(SettingId::UpdatesChannel)
        .control(control, width)
        .draw(cx)
}

fn check_now(cx: &Cx<'_>) -> El {
    let check = |label: &str| {
        button(
            "settings-updates-check-btn",
            label,
            cx,
            |st: &mut AppState| st.check_for_updates(),
        )
    };
    let (control, width) = match &cx.s.updates.status {
        UpdateStatus::ReadyToRestart { .. } => (
            main_button(
                "settings-updates-restart-btn",
                "Restart to update",
                cx,
                |st: &mut AppState| st.restart_to_update(),
            ),
            150.0,
        ),
        UpdateStatus::Available(release) => {
            let url = release.release_url.clone();
            let open = main_button(
                "settings-updates-open-btn",
                "Open release ↗",
                cx,
                move |_: &mut AppState, tx: &mut Tx| {
                    let _ = tx.open_url(&url);
                },
            )
            .role("link");
            (
                row()
                    .gap(8.0)
                    .center_y()
                    .child(check("Check again"))
                    .child(open),
                240.0,
            )
        }
        status if status.is_busy() => (
            button(
                "settings-updates-busy-btn",
                "Checking…",
                cx,
                |_: &mut AppState| {},
            )
            .disabled(true),
            90.0,
        ),
        _ => (check("Check for updates"), 140.0),
    };
    Line::new("settings-updates-now", "Check now")
        .about(cx.s.updates.status.status_line())
        .control(control, width)
        .draw(cx)
}

fn about(cx: &Cx<'_>) -> El {
    Line::new(
        "settings-about",
        format!("GlintDiff {}", glintdiff_core::APP_VERSION),
    )
    .about("What it is made of, its licence, and the details a bug report needs.")
    .control(
        button(
            "settings-about-btn",
            "About and diagnostics",
            cx,
            |st: &mut AppState| st.open_about_modal(),
        ),
        160.0,
    )
    .draw(cx)
}

/// Where the settings are written, or that they are not.
fn settings_file(cx: &Cx<'_>) -> El {
    let paths = &cx.s.config_paths;
    let line = Line::new("settings-file", "Settings file");
    if paths.file().is_none() {
        return line
            .about(
                "There is no folder to keep settings in. A change lasts until GlintDiff is closed.",
            )
            .draw(cx);
    }
    let line = line.about(paths.file_label());
    if paths.old_file_in_use().is_some() {
        return line
            .note(
                "old",
                "The old file is read until you change a setting.",
                Tone::Quiet,
            )
            .draw(cx);
    }
    line.draw(cx)
}
