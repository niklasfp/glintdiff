//! Settings: its pages and their search, a change that applies as it is made, and what that
//! leaves in `config.toml`.
//!
//! Every test writes to a file of its own. A state without one keeps its changes to itself.

use std::path::PathBuf;

use super::*;
use crate::settings::{
    FILE_PROBLEM_KEY, RowRef, SETTINGS_CONTENT_KEY, SETTINGS_PAGE_KEY, SETTINGS_SEARCH_INPUT_KEY,
    SettingsSection, text_settings,
};
use glintdiff_core::assistant_setup::AssistantField;
use glintdiff_core::config::{
    AnimationMode, AppConfig, AssistantBackend, AtlassianBackend, FontConfig, McpServerConfig,
    Renderer, UpdateChannel, UpdateCheckMode,
};
use glintdiff_core::config_paths::ConfigPaths;
use glintdiff_core::preview::{PreviewClass, PreviewMode};
use glintdiff_core::settings_changes::{ChangeTracker, SettingId};

const GITHUB_TOKEN: SettingId = SettingId::Provider(ProviderKind::GitHub, SetupField::Token);

/// A settings file of the test's own.
pub(super) struct SettingsFile {
    _dir: TempDir,
    pub path: PathBuf,
}

impl SettingsFile {
    /// One that says `text`.
    pub fn new(text: &str) -> Self {
        let file = Self::missing();
        std::fs::write(&file.path, text).unwrap();
        file
    }

    /// None yet.
    pub fn missing() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        Self { _dir: dir, path }
    }

    pub fn text(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap()
    }

    pub fn config(&self) -> AppConfig {
        AppConfig::load_from(&self.path).unwrap()
    }
}

/// A start with that file and no `--theme`.
pub(super) fn start(fx: &Fixture, file: &SettingsFile) -> AppState {
    let config = GuiConfig {
        cli_theme: None,
        ..fx.config.clone()
    };
    let mut state = AppState::from_config_at(config, &ConfigPaths::for_file(&file.path), false);
    state.fonts_ui.catalog = test_font_catalog();
    state
}

/// A window with Settings open at `section`.
pub(super) fn window_at(state: AppState, section: SettingsSection) -> Runtime<AppState> {
    let mut rt = polled_window(state);
    show(&mut rt, section);
    rt
}

pub(super) fn show(rt: &mut Runtime<AppState>, section: SettingsSection) {
    rt.update(|s, _| s.open_settings_at(section));
    settle(rt);
    assert_eq!(rt.state.settings.section, section);
}

/// Puts the keyboard into the field keyed `key`, and types `text` in place of what is there.
pub(super) fn retype(rt: &mut Runtime<AppState>, key: &str, text: &str) {
    click_shown(rt, key);
    assert!(field_has_focus(rt, key), "{key} did not take the keyboard");
    window_key(rt, Key::Command('a'), command());
    window_key(rt, Key::Backspace, plain());
    if !text.is_empty() {
        window_key(rt, Key::Text(text.to_string()), plain());
    }
}

/// Searches Settings for `query`.
pub(super) fn search(rt: &mut Runtime<AppState>, query: &str) {
    rt.update(|s, _| s.settings.search_query = rune::TextEdit::new(query));
    settle(rt);
}

fn badge(rt: &Runtime<AppState>, section: SettingsSection) -> Option<String> {
    let key = format!("{}-badge", section.key_id());
    rt.find(&key).map(|_| text_of_key(rt, &key))
}

/// Every setting away from its default.
fn everything_changed() -> AppConfig {
    let mut c = AppConfig::default();
    c.updates.check = UpdateCheckMode::Auto;
    c.updates.channel = UpdateChannel::Prerelease;
    c.ui.remember_recent_repositories = !c.ui.remember_recent_repositories;
    c.ui.terminal_mouse = !c.ui.terminal_mouse;
    let ops = "https://ops.example.com/<num>".to_string();
    let pattern = glintdiff_core::autolinks::Autolink {
        key_prefix: "OPS-".to_string(),
        url_template: ops,
        is_alphanumeric: false,
    };
    c.issue_links.store(&pattern).unwrap();
    c.issue_links.from_host = false;
    c.ui.theme = "nord".to_string();
    c.ui.inspector_open = !c.ui.inspector_open;
    c.ui.renderer = "cpu".to_string();
    c.ui.fonts.code.family = "Menlo".to_string();
    c.ui.fonts.code.size += 1.0;
    c.ui.fonts.code.line_height += 0.1;
    c.ui.fonts.code.letter_spacing += 0.1;
    c.ui.fonts.code.bold_weight = 800;
    c.ui.fonts.interface.family = "Georgia".to_string();
    c.ui.fonts.interface.size += 1.0;
    c.ui.fonts.interface.line_height += 0.1;
    c.ui.fonts.interface.letter_spacing += 0.1;
    c.ui.animations.mode = AnimationMode::Off;
    c.ui.animations.speed_scale = 0.5;
    c.ui.animations.panel_transitions = !c.ui.animations.panel_transitions;
    c.ui.animations.modal_transitions = !c.ui.animations.modal_transitions;
    c.ui.animations.smooth_scroll = !c.ui.animations.smooth_scroll;
    c.ui.animations.landing_highlight = !c.ui.animations.landing_highlight;
    c.diff.context_lines += 2;
    c.diff.ignore_whitespace = !c.diff.ignore_whitespace;
    c.diff.soft_wrap = !c.diff.soft_wrap;
    c.diff.side_by_side_min_cols += 20;
    c.diff.overview_rail = !c.diff.overview_rail;
    for class in [
        PreviewClass::Image,
        PreviewClass::Svg,
        PreviewClass::Markdown,
        PreviewClass::Html,
        PreviewClass::Table,
    ] {
        let other = c.diff.preview.mode(class).toggle();
        c.diff.preview.set_mode(class, other);
    }
    c.comments.labels = LabelSet::with_custom([glintdiff_core::comment_labels::CustomLabel {
        name: "praise".to_string(),
        icon: glintdiff_core::comment_labels::LabelIcon::Star,
        blocking: false,
    }])
    .to_config();
    c.editor.command = Some("code --goto {path}:{line}".to_string());
    c.review_queue.enabled = !c.review_queue.enabled;
    c.review_queue.refresh_after_minutes = 30;
    c.review_queue.views = glintdiff_core::review_queue::builtin_views();
    c.review_queue.home_view = "Mine".to_string();
    c.github.host = Some("git.example.com".to_string());
    c.github.token_env = Some("GITHUB_TOKEN".to_string());
    c.assistant.backend = AssistantBackend::Acp;
    c.assistant.acp.command = "opencode acp".to_string();
    c.assistant.allow_code_mode = true;
    c.mcp_servers.insert(
        "linear".to_string(),
        McpServerConfig::Stdio {
            command: "linear-mcp".to_string(),
            args: Vec::new(),
            env: Default::default(),
        },
    );
    c
}

// ----- Pages and the search --------------------------------------------------------------------

/// The rows of the dialog there was before, by the page they are on now.
const ROWS: &[(SettingsSection, &[&str])] = &[
    (
        SettingsSection::General,
        &[
            "settings-updates-check",
            "settings-updates-channel",
            "settings-updates-now",
            "settings-toggle-recent",
            "settings-toggle-terminal-mouse",
            "settings-about",
            "settings-file",
        ],
    ),
    (
        SettingsSection::Appearance,
        &[
            "settings-theme",
            "settings-toggle-inspector",
            "settings-renderer",
            "settings-font-code-family",
            "settings-font-code-size",
            "settings-font-code-line-height",
            "settings-font-code-letter-spacing",
            "settings-font-code-bold-weight",
            "settings-font-interface-family",
            "settings-font-interface-size",
            "settings-font-interface-line-height",
            "settings-font-interface-letter-spacing",
            "settings-anim-mode",
            "settings-anim-speed",
            "settings-anim-panels",
            "settings-anim-modals",
            "settings-anim-scroll",
            "settings-anim-landing",
        ],
    ),
    (
        SettingsSection::Diff,
        &[
            "settings-context-lines",
            "settings-diff-ws",
            "settings-diff-wrap",
            "settings-sbs-cols",
            "settings-diff-overview-rail",
            "settings-preview-image",
            "settings-preview-svg",
            "settings-preview-markdown",
            "settings-preview-html",
            "settings-preview-table",
        ],
    ),
    (SettingsSection::Comments, &["settings-labels-list"]),
    (SettingsSection::Editor, &["settings-editor-command"]),
    (
        SettingsSection::Providers,
        &[
            "settings-github-method",
            "settings-github-host",
            "settings-github-token",
            "settings-atlassian-method",
        ],
    ),
    (
        SettingsSection::QueueViews,
        &[
            "settings-toggle-review-queue",
            "settings-review-queue-refresh",
            "settings-home-view",
            "settings-views-list",
        ],
    ),
    (
        SettingsSection::Patterns,
        &[
            "settings-links-all",
            "settings-links-from-host",
            "settings-links-repository",
            "settings-links-host",
        ],
    ),
    (
        SettingsSection::Assistant,
        &[
            "settings-assistant-backend",
            "settings-assistant-persist-history",
            "settings-assistant-allow-code-mode",
        ],
    ),
];

#[test]
fn every_setting_is_on_one_page_and_its_name_finds_it() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut state = start(&fx, &file);
    state.app_config.assistant.backend = AssistantBackend::Acp;
    state.app_config.assistant.acp.command = "opencode acp".to_string();
    let mut rt = window_at(state, SettingsSection::General);
    assert_eq!(ROWS.len(), SettingsSection::ALL.len());
    let mut missed = Vec::new();
    for &(section, rows) in ROWS {
        show(&mut rt, section);
        assert_eq!(text_of_key(&rt, "settings-heading"), section.label());
        for &(other, rows) in ROWS {
            for row in rows {
                assert_eq!(
                    rt.find(row).is_some(),
                    other == section,
                    "{section:?} {row}"
                );
            }
        }
        // What a row is called finds it from anywhere.
        let titles: Vec<(&str, String)> = rows
            .iter()
            .map(|row| (*row, text_of_key(&rt, &format!("{row}-title"))))
            .collect();
        for (row, title) in titles {
            search(&mut rt, &title);
            if rt.find(row).is_none() || badge(&rt, section).is_none() {
                missed.push(format!("{row}: {title}"));
            }
        }
    }
    assert!(missed.is_empty(), "not found by its name: {missed:#?}");
}

#[test]
fn every_changed_setting_has_a_row_and_is_counted() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let config = everything_changed();
    let mut state = start(&fx, &file);
    state.settings = crate::settings::GuiSettingsState::of(&config);
    state.app_config = config;
    let mut rt = window_at(state, SettingsSection::General);
    let tracker = ChangeTracker::default();
    let counts: Vec<usize> = SettingsSection::ALL
        .into_iter()
        .map(|section| {
            tracker
                .changes(&rt.state.app_config, &rt.state.settings.providers)
                .counts(section.changes_section())
                .changed()
        })
        .collect();
    // All of General, Appearance and Diff & navigation, the one of Comment labels and Editor,
    // GitHub's host and token and the MCP server, the four of the Review Queue
    // and the two of the issue links.
    assert_eq!(counts[..8], [4, 18, 10, 1, 1, 3, 4, 2]);
    for (section, changed) in SettingsSection::ALL.into_iter().zip(&counts) {
        show(&mut rt, section);
        let shown = (*changed > 0).then(|| changed.to_string());
        assert_eq!(badge(&rt, section), shown, "{section:?}");
        assert_eq!(
            rt.find("settings-reset-section-btn").is_some(),
            *changed > 0,
            "{section:?}"
        );
        if *changed > 0 {
            assert_eq!(
                text_of_key(&rt, "settings-summary"),
                format!("{changed} changed from the default")
            );
        }
    }
    // "Changed only" shows a row for each of them.
    click(&mut rt, "settings-modified-only");
    settle(&mut rt);
    for (section, changed) in SettingsSection::ALL.into_iter().zip(&counts) {
        let shown = (*changed > 0).then(|| changed.to_string());
        assert_eq!(badge(&rt, section), shown, "{section:?}");
    }
    assert!(rt.find("settings-entry-mcp-server-linear").is_some());
}

#[test]
fn nothing_is_marked_while_everything_is_at_its_default() {
    let fx = create_fixture();
    let mut rt = window_at(
        start(&fx, &SettingsFile::missing()),
        SettingsSection::General,
    );
    for section in SettingsSection::ALL {
        show(&mut rt, section);
        assert_eq!(badge(&rt, section), None);
        assert!(rt.find("settings-summary").is_none(), "{section:?}");
        assert!(rt.find("settings-reset-section-btn").is_none());
        let resets: Vec<String> = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .filter_map(|e| e.key)
            .filter(|key| key.ends_with("-reset"))
            .collect();
        assert!(resets.is_empty(), "{section:?}: {resets:?}");
    }
    click(&mut rt, "settings-modified-only");
    settle(&mut rt);
    assert!(rt.find("settings-search-empty").is_some());
    assert!(drawn_text(&rt).contains("Every setting is at its default."));
    click(&mut rt, "settings-clear-search-empty");
    settle(&mut rt);
    assert!(!rt.state.settings.modified_only);
}

#[test]
fn the_search_reaches_every_page_and_counts_what_it_finds() {
    let fx = create_fixture();
    let mut rt = window_at(start(&fx, &SettingsFile::missing()), SettingsSection::Diff);
    let appearance = SettingsSection::Appearance;

    search(&mut rt, "letter spacing");
    assert!(rt.find("settings-font-code-letter-spacing").is_some());
    assert!(rt.find("settings-font-interface-letter-spacing").is_some());
    assert!(rt.find("settings-font-code-size").is_none());
    assert!(rt.find("settings-diff-ws").is_none());
    assert_eq!(badge(&rt, appearance).as_deref(), Some("2"));

    search(&mut rt, "font");
    assert!(rt.find("settings-font-code-family").is_some());
    assert!(rt.find("settings-font-interface-size").is_some());
    assert_eq!(badge(&rt, appearance).as_deref(), Some("9"));
    search(&mut rt, "motion");
    assert_eq!(badge(&rt, appearance).as_deref(), Some("6"));
    search(&mut rt, "window");
    assert!(rt.find("settings-toggle-inspector").is_some());
    assert!(rt.find("settings-toggle-recent").is_some());
    assert!(rt.find("settings-renderer").is_some());
    search(&mut rt, "graphics driver");
    assert!(rt.find("settings-renderer").is_some());
    assert!(rt.find("settings-toggle-inspector").is_none());
    for query in ["mouse", "wheel", "terminal", "select text"] {
        search(&mut rt, query);
        assert!(rt.find("settings-toggle-terminal-mouse").is_some());
        assert!(rt.find("settings-toggle-recent").is_none(), "{query}");
    }

    // A sample shows with the rows it is a sample of, never by itself.
    for query in ["preview", "default"] {
        search(&mut rt, query);
        for key in [
            "settings-font-code-preview",
            "settings-font-interface-preview",
        ] {
            assert!(rt.find(key).is_none(), "{query}: {key}");
        }
    }

    search(&mut rt, "no such setting");
    assert!(rt.find("settings-search-empty").is_some());

    // The name of a page over what was found there leads to all of it.
    search(&mut rt, "whitespace");
    click(&mut rt, "settings-nav-diff-found");
    settle(&mut rt);
    assert!(rt.state.settings.search_query.text.is_empty());
    assert_eq!(rt.state.settings.section, SettingsSection::Diff);
    assert!(rt.find("settings-context-lines").is_some());
}

#[test]
fn a_changed_setting_is_found_by_what_it_is() {
    let fx = create_fixture();
    let file =
        SettingsFile::new("[ui.fonts.code]\nsize = 14.0\n\n[ui.fonts.interface]\nsize = 14.0\n");
    let mut rt = window_at(start(&fx, &file), SettingsSection::Diff);
    for word in ["changed", "modified"] {
        search(&mut rt, word);
        assert!(rt.find("settings-font-code-size").is_some(), "{word}");
        assert!(rt.find("settings-font-code-line-height").is_none());
    }
    click(&mut rt, "settings-modified-only");
    search(&mut rt, "interface");
    assert!(rt.find("settings-font-interface-size").is_some());
    assert!(rt.find("settings-font-code-size").is_none());
}

#[test]
fn settings_open_at_general_whatever_page_was_left() {
    let fx = create_fixture();
    let mut rt = window_at(start(&fx, &SettingsFile::missing()), SettingsSection::Diff);
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.settings.open);
    window_key(&mut rt, Key::Command(','), command());
    settle(&mut rt);
    assert!(rt.state.settings.open);
    assert_eq!(SettingsSection::ALL[0], SettingsSection::General);
    assert_eq!(rt.state.settings.section, SettingsSection::General);
    assert!(rt.find("settings-updates-check").is_some());
    // The same keys take it away again.
    window_key(&mut rt, Key::Command(','), command());
    assert!(!rt.state.settings.open);
    assert!(rt.find(SETTINGS_PAGE_KEY).is_none());
}

// ----- A change --------------------------------------------------------------------------------

#[test]
fn a_change_shows_at_once_and_is_there_after_a_restart() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut state = start(&fx, &file);
    state.composer_body.text = "in-progress draft".to_string();
    let path = state.selected_path.clone();
    let mut rt = window_at(state, SettingsSection::Appearance);
    assert_eq!(rt.state.theme_spec, "dark");
    assert!(!file.path.exists(), "opening Settings writes nothing");

    click_shown(&mut rt, "settings-theme-nord");
    assert_eq!(rt.state.theme_spec, "nord");
    click_shown(&mut rt, "settings-toggle-inspector-control");
    assert!(rt.state.inspector_open);
    click_shown(&mut rt, "settings-font-code-size-inc");
    click_shown(&mut rt, "settings-anim-mode-choice/segment2");
    show(&mut rt, SettingsSection::Diff);
    click_shown(&mut rt, "settings-diff-ws-control");
    assert!(rt.state.diff_opts.ignore_whitespace);
    click_shown(&mut rt, "settings-preview-markdown-control");
    assert_eq!(rt.state.preview.modes.markdown, PreviewMode::Preview);
    show(&mut rt, SettingsSection::General);
    click_shown(&mut rt, "settings-updates-channel-choice/segment1");

    // Nothing of the review moved, and nothing that was being written is gone.
    window_key(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.composer_body.text, "in-progress draft");
    assert_eq!(rt.state.selected_path, path);
    assert_eq!(code_style(&rt).size, 12.5);

    let next = start(&fx, &file);
    assert_eq!(next.app_config, rt.state.app_config);
    assert_eq!(next.theme_spec, "nord");
    assert!(next.inspector_open);
    assert!(next.diff_opts.ignore_whitespace);
    assert_eq!(next.preview.modes.markdown, PreviewMode::Preview);
    assert_eq!(next.app_config.updates.channel, UpdateChannel::Prerelease);
    assert_eq!(next.app_config.ui.animations.mode, AnimationMode::Off);
}

/// What someone wrote by hand: comments, an order and blank lines of their own, keys this
/// version does not know, a default written out, Windows line endings and no line end last.
const BY_HAND: &str = "\u{feff}# my settings\r\n\r\n[future]\r\nflag = true # keep\r\n\r\n\
    [diff]\r\n# four is plenty\r\ncontext_lines = 4\r\nsoft_wrap   =   false\r\nlens = 'x'\r\n\r\n\r\n\
    [ui]\r\ntheme = \"nord\" # dusk";

#[test]
fn a_change_leaves_the_rest_of_the_file_byte_for_byte() {
    let fx = create_fixture();
    let file = SettingsFile::new(BY_HAND);
    let mut rt = window_at(start(&fx, &file), SettingsSection::Appearance);
    assert_eq!(rt.state.app_config.diff.context_lines, 4);

    click_shown(&mut rt, "settings-theme-dracula");
    let expected = BY_HAND.replace("\"nord\"", "\"dracula\"");
    assert_eq!(file.text(), expected);

    // Reset takes the line of that setting out and nothing else.
    show(&mut rt, SettingsSection::Diff);
    click_shown(&mut rt, "settings-context-lines-reset");
    assert_eq!(rt.state.app_config.diff.context_lines, 3);
    let after = file.text();
    assert!(!after.contains("context_lines"), "{after}");
    for kept in [
        "\u{feff}# my settings\r\n\r\n[future]\r\nflag = true # keep\r\n\r\n[diff]\r\n",
        "soft_wrap   =   false\r\nlens = 'x'\r\n\r\n\r\n[ui]\r\ntheme = \"dracula\" # dusk",
    ] {
        assert!(after.contains(kept), "{after:?}");
    }
}

#[test]
fn two_windows_keep_each_other_s_changes() {
    let fx = create_fixture();
    let file = SettingsFile::new("# shared\n");
    let mut one = window_at(start(&fx, &file), SettingsSection::Appearance);
    let mut two = window_at(start(&fx, &file), SettingsSection::Diff);

    click_shown(&mut one, "settings-theme-nord");
    click_shown(&mut two, "settings-diff-ws-control");
    click_shown(&mut one, "settings-toggle-inspector-control");
    // The terminal app, or an editor, between them.
    ConfigPaths::for_file(&file.path)
        .update(|c| {
            c.ui.terminal_mouse = false;
            true
        })
        .unwrap();
    click_shown(&mut two, "settings-diff-wrap-control");

    let saved = file.config();
    assert_eq!(saved.ui.theme, "nord");
    assert!(saved.ui.inspector_open);
    assert!(saved.diff.ignore_whitespace && saved.diff.soft_wrap);
    assert!(!saved.ui.terminal_mouse);
    assert!(file.text().starts_with("# shared\n"));
    // The one that wrote last runs with all of it, and the other from its next change or the
    // next time its Settings opens.
    assert_eq!(two.state.app_config, saved);
    assert_eq!(two.state.theme_spec, "nord");
    assert!(!one.state.app_config.diff.soft_wrap);
    window_key(&mut one, Key::Escape, plain());
    show(&mut one, SettingsSection::Diff);
    assert_eq!(one.state.app_config, saved);
}

#[test]
fn a_drag_of_a_slider_shows_at_once_and_is_written_once() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = window_at(start(&fx, &file), SettingsSection::Diff);
    let lines = SettingId::ContextLines;
    for n in [5, 9, 12] {
        rt.update(|s, _| s.slide_setting(lines, false, |c| c.diff.context_lines = n));
        settle(&mut rt);
        assert_eq!(
            text_of_key(&rt, "settings-context-slider-value"),
            format!("{n} lines")
        );
        assert!(!file.path.exists(), "nothing is written during a drag");
    }
    rt.update(|s, _| s.slide_setting(lines, true, |c| c.diff.context_lines = 14));
    assert_eq!(file.config().diff.context_lines, 14);
    assert_eq!(rt.state.diff_opts.context_lines, 14);
}

#[test]
fn other_context_lines_make_the_diff_again_and_leave_the_reader_there() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut state = start(&fx, &file);
    let path = state.selected_path.clone().unwrap();
    let cursor = state.active_diff_cursor;
    assert!(cursor.is_some());
    state.open_settings();
    assert!(state.change_setting(SettingId::ContextLines, |c| c.diff.context_lines = 0));
    assert_eq!(state.selected_path.as_deref(), Some(path.as_str()));
    assert_eq!(state.active_diff_cursor, cursor);
    assert_eq!(state.diff_opts.context_lines, 0);
    assert!(state.settings.open);
}

#[test]
fn the_motion_setting_comes_before_what_the_system_asks_for() {
    let fx = create_fixture();
    let mut rt = window_at(
        start(&fx, &SettingsFile::missing()),
        SettingsSection::Appearance,
    );
    rt.set_system_reduced_motion(true);
    settle(&mut rt);
    assert!(rt.state.effective_animations().is_reduced_motion(true));
    assert!(text_of_key(&rt, "settings-anim-mode-about").contains("nothing moves"));
    click_shown(&mut rt, "settings-anim-mode-choice/segment1");
    assert!(!rt.state.effective_animations().is_reduced_motion(true));
    click_shown(&mut rt, "settings-speed-Fast");
    assert!(rt.state.app_config.ui.animations.speed_scale < 1.0);
    rt.set_system_reduced_motion(false);
    click_shown(&mut rt, "settings-anim-mode-choice/segment2");
    assert!(rt.state.effective_animations().is_reduced_motion(false));
}

#[test]
fn a_kind_of_file_opens_as_its_row_says() {
    let fx = create_preview_fixture();
    let file = SettingsFile::missing();
    let mut rt = window_at(start(&fx, &file), SettingsSection::Diff);
    assert_eq!(rt.state.preview.modes.markdown, PreviewMode::Source);
    click_shown(&mut rt, "settings-preview-markdown-control");
    assert_eq!(
        file.config().diff.preview.markdown,
        PreviewMode::Preview,
        "{}",
        file.text()
    );
    window_key(&mut rt, Key::Escape, plain());
    rt.update(|s, _| s.open_repo_file("NOTES.md", true));
    assert!(rt.state.preview.active, "Markdown now opens rendered");
}

// ----- Reset -----------------------------------------------------------------------------------

#[test]
fn reset_puts_one_setting_back_and_leaves_the_others() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = window_at(start(&fx, &file), SettingsSection::Appearance);
    for _ in 0..4 {
        click_shown(&mut rt, "settings-font-code-size-inc");
    }
    click_shown(&mut rt, "settings-font-interface-size-inc");
    assert_eq!(code_size(&rt), 14.0);
    assert_eq!(
        badge(&rt, SettingsSection::Appearance).as_deref(),
        Some("2")
    );
    assert!(rt.find("settings-font-code-line-height-reset").is_none());

    click_shown(&mut rt, "settings-font-code-size-reset");
    assert_eq!(code_size(&rt), 12.0);
    assert_eq!(rt.state.app_config.ui.fonts.interface.size, 13.0);
    assert!(rt.find("settings-font-code-size-reset").is_none());
    let text = file.text();
    assert_eq!(text.matches("size").count(), 1, "{text}");
    assert!(text.contains("[ui.fonts.interface]\nsize = 13"), "{text}");
}

fn code_size(rt: &Runtime<AppState>) -> f32 {
    rt.state.app_config.ui.fonts.code.size
}

#[test]
fn a_default_someone_wrote_down_stays_until_that_setting_changes() {
    let fx = create_fixture();
    let file = SettingsFile::new("[diff]\nsoft_wrap = false\nignore_whitespace = true\n");
    let mut rt = window_at(start(&fx, &file), SettingsSection::Diff);
    assert!(
        rt.find("settings-diff-wrap-reset").is_none(),
        "it is the default"
    );
    click_shown(&mut rt, "settings-diff-ws-reset");
    assert_eq!(file.text(), "[diff]\nsoft_wrap = false\n");
    click_shown(&mut rt, "settings-diff-wrap-control");
    assert_eq!(file.text(), "[diff]\nsoft_wrap = true\n");
    click_shown(&mut rt, "settings-diff-wrap-control");
    assert!(!file.text().contains("soft_wrap"), "{}", file.text());
}

#[test]
fn reset_these_asks_first_and_does_only_its_page() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut state = start(&fx, &file);
    state.open_settings();
    let changed = everything_changed();
    assert!(state.change_setting(SettingId::Theme, |c| *c = changed.clone()));
    let mut rt = window_at(state, SettingsSection::General);

    click(&mut rt, "settings-reset-section-btn");
    settle(&mut rt);
    let dialog = "settings-reset-dialog";
    assert_eq!(accessible(&rt, dialog).1, "Reset General to the defaults?");
    let drawn = drawn_text(&rt);
    for named in ["Update checks", "Release channel"] {
        // On its row, and in the question.
        assert_eq!(drawn.matches(named).count(), 2, "{named}: {drawn}");
    }
    assert!(!drawn.contains("updates.check"), "{drawn}");
    assert_eq!(rt.state.app_config, changed, "nothing is reset yet");
    // `Esc` keeps them, and the page stays.
    window_key(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(rt.find(dialog).is_none() && rt.state.settings.open);
    assert_eq!(rt.state.app_config, changed);

    click(&mut rt, "settings-reset-section-btn");
    settle(&mut rt);
    click(&mut rt, "settings-reset-confirm");
    settle(&mut rt);
    let mut expected = changed.clone();
    expected.updates = AppConfig::default().updates;
    expected.ui.remember_recent_repositories = true;
    expected.ui.terminal_mouse = true;
    assert_eq!(rt.state.app_config, expected);
    assert_eq!(file.config(), expected);

    // Each other page the same way, until the file has nothing in it that is not a default.
    for section in SettingsSection::ALL {
        show(&mut rt, section);
        if rt.find("settings-reset-section-btn").is_none() {
            continue;
        }
        rt.update(|s, _| s.ask_reset_section());
        settle(&mut rt);
        click(&mut rt, "settings-reset-confirm");
        settle(&mut rt);
        assert_eq!(badge(&rt, section), None, "{section:?}");
    }
    assert_eq!(rt.state.app_config, AppConfig::default());
    assert_eq!(file.config(), AppConfig::default());
    assert_eq!(rt.state.theme_spec, "dark");
}

#[test]
fn the_question_calls_each_row_what_its_page_calls_it() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut state = start(&fx, &file);
    state.open_settings();
    let changed = everything_changed();
    assert!(state.change_setting(SettingId::Theme, |c| *c = changed.clone()));
    let mut rt = window_at(state, SettingsSection::General);
    for section in SettingsSection::ALL {
        show(&mut rt, section);
        if rt.find("settings-reset-section-btn").is_none() {
            continue;
        }
        let titles: Vec<String> = rt
            .elements()
            .into_iter()
            .filter_map(|e| e.key)
            .filter(|key| key.starts_with("settings-") && key.ends_with("-title"))
            .map(|key| text_of_key(&rt, &key))
            .collect();
        let rows = rt.state.changed_rows(section);
        rt.update(|s, _| s.ask_reset_section());
        settle(&mut rt);
        let names: Vec<String> = (0..rows.len().min(12))
            .map(|at| text_of_key(&rt, &format!("settings-reset-name-{at}")))
            .collect();
        window_key(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        for (at, name) in names.iter().enumerate() {
            let title = name.rsplit(": ").next().unwrap();
            assert!(titles.iter().any(|t| t == title), "{section:?}: {name}");
            // Two rows of one name are told apart by their group.
            assert!(!names[..at].contains(name), "{section:?}: {name}");
            assert!(
                titles.iter().filter(|t| *t == title).count() == 1 || name.contains(": "),
                "{section:?}: {name}"
            );
        }
    }
}

#[test]
fn an_entry_of_the_file_without_a_row_of_its_own_can_be_removed() {
    let fx = create_fixture();
    let text = "[mcp_servers.linear]\ntransport = \"stdio\"\ncommand = \"linear-mcp\"\n\n\
                [diff]\ncontext_lines = 5\n";
    let file = SettingsFile::new(text);
    let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
    assert_eq!(badge(&rt, SettingsSection::Providers).as_deref(), Some("1"));
    let row = "settings-entry-mcp-server-linear";
    assert!(text_of_key(&rt, &format!("{row}-title")).contains("linear"));
    click_shown(&mut rt, &format!("{row}-reset"));
    assert!(rt.find(row).is_none());
    assert!(rt.state.app_config.mcp_servers.is_empty());
    assert!(!file.text().contains("linear"), "{}", file.text());
    assert_eq!(file.config().diff.context_lines, 5);
}

// ----- Texts -----------------------------------------------------------------------------------

#[test]
fn a_text_applies_on_enter_and_when_its_field_is_left() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = window_at(start(&fx, &file), SettingsSection::Editor);
    let input = "settings-editor-command-input";

    retype(&mut rt, input, "nvim +{line} {path}");
    assert_eq!(rt.state.app_config.editor.command, None, "still typing");
    assert!(!file.path.exists());
    assert_eq!(
        text_of_key(&rt, "settings-editor-runs"),
        "Runs: nvim +42 src/main.rs"
    );
    window_key(&mut rt, Key::Enter, plain());
    assert_eq!(
        file.config().editor.command.as_deref(),
        Some("nvim +{line} {path}")
    );

    // Leaving the field: with Tab, with another page, with Esc.
    retype(&mut rt, input, "zed {path}:{line}");
    window_key(&mut rt, Key::Tab, plain());
    assert_eq!(
        file.config().editor.command.as_deref(),
        Some("zed {path}:{line}")
    );
    retype(&mut rt, input, "code {path}");
    click(&mut rt, "settings-nav-diff");
    settle(&mut rt);
    assert_eq!(file.config().editor.command.as_deref(), Some("code {path}"));
    show(&mut rt, SettingsSection::Editor);
    retype(&mut rt, input, "");
    rt.update(|s, _| s.close_settings());
    settle(&mut rt);
    assert_eq!(rt.state.app_config.editor.command, None);
    assert!(!file.text().contains("command"), "{}", file.text());
}

#[test]
fn a_raw_key_is_refused_with_its_reason_and_stays_out_of_the_file() {
    let fx = create_fixture();
    let file = SettingsFile::new("# mine\n");
    let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
    let raw = "ghp_raw_secret_token";
    retype(&mut rt, "settings-github-token-input", raw);
    window_key(&mut rt, Key::Enter, plain());
    let why = text_of_key(&rt, "settings-github-token-refused");
    assert!(why.contains("Raw keys are not accepted"), "{why}");
    assert!(!why.contains("ghp_"), "{why}");
    assert_eq!(rt.state.app_config.github.token_env, None);
    // It keeps what was typed, on another page and back, and quitting asks about it.
    show(&mut rt, SettingsSection::Diff);
    show(&mut rt, SettingsSection::Providers);
    assert_eq!(rt.state.settings.texts[&GITHUB_TOKEN].edit.text, raw);
    assert!(rt.find("settings-github-token-refused").is_some());
    assert_eq!(file.text(), "# mine\n");
    assert!(
        rt.state
            .status_message
            .as_deref()
            .is_none_or(|m| !m.contains("ghp_"))
    );

    // Typing on takes the reason away, and a name in its place is applied.
    retype(&mut rt, "settings-github-token-input", "GITHUB_TOKEN");
    assert!(rt.find("settings-github-token-refused").is_none());
    window_key(&mut rt, Key::Enter, plain());
    assert_eq!(
        file.config().github.token_env.as_deref(),
        Some("GITHUB_TOKEN")
    );

    // Reset takes a refused text with it.
    retype(&mut rt, "settings-github-token-input", raw);
    window_key(&mut rt, Key::Enter, plain());
    click_shown(&mut rt, "settings-github-token-reset");
    assert_eq!(rt.state.app_config.github.token_env, None);
    assert_eq!(rt.state.settings.texts[&GITHUB_TOKEN].edit.text, "");
    assert!(rt.find("settings-github-token-refused").is_none());
}

#[test]
fn escape_leaves_a_field_before_it_leaves_settings() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = window_at(start(&fx, &file), SettingsSection::Editor);
    retype(&mut rt, "settings-editor-command-input", "zed {path}");
    window_key(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(rt.state.settings.open);
    assert_eq!(focused_element(&rt).as_deref(), Some(SETTINGS_PAGE_KEY));
    assert_eq!(file.config().editor.command.as_deref(), Some("zed {path}"));
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.settings.open);
}

#[test]
fn a_connection_is_used_once_it_is_filled_in() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
    assert!(rt.find("settings-atlassian-base-url").is_none());
    let mcp = "settings-atlassian-mcp-server";
    let token = "settings-atlassian-mcp-token";

    // MCP asks for a server and nothing else, and says that it is missing.
    click_shown(&mut rt, "settings-atlassian-method-choice/segment1");
    assert!(rt.find(mcp).is_some() && rt.find(token).is_none());
    assert!(text_of_key(&rt, "settings-atlassian-problem").contains("used until then"));
    assert_eq!(
        rt.state.app_config.atlassian.backend,
        AtlassianBackend::default()
    );
    assert!(!file.path.exists());

    // An address is a hosted server, which can want a token. A command is a local one.
    retype(
        &mut rt,
        &format!("{mcp}-input"),
        "https://mcp.example.com/v1/mcp",
    );
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(rt.find(token).is_some());
    assert!(rt.find("settings-atlassian-problem").is_none());
    assert_eq!(file.config().atlassian.backend, AtlassianBackend::Mcp);
    retype(
        &mut rt,
        &format!("{mcp}-input"),
        "docker mcp gateway run --servers atlassian",
    );
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(rt.find(token).is_none());
    match file.config().mcp_servers.get("atlassian") {
        Some(McpServerConfig::Stdio { command, args, .. }) => {
            assert_eq!(command, "docker");
            assert_eq!(args, &["mcp", "gateway", "run", "--servers", "atlassian"]);
        }
        other => panic!("{other:?}"),
    }
}

// ----- The theme and the fonts -----------------------------------------------------------------

#[test]
fn a_theme_given_on_the_command_line_wins_and_is_never_written() {
    let fx = create_fixture();
    let file = SettingsFile::new("[ui]\ntheme = \"nord\"\n");
    let config = GuiConfig {
        cli_theme: Some("light".to_string()),
        ..fx.config.clone()
    };
    let state = AppState::from_config_at(config, &ConfigPaths::for_file(&file.path), false);
    let mut rt = window_at(state, SettingsSection::Appearance);
    assert_eq!(rt.state.theme_spec, "light");
    let note = text_of_key(&rt, "settings-theme-session");
    assert!(note.contains("--theme light"), "{note}");

    click_shown(&mut rt, "settings-toggle-inspector-control");
    assert!(!file.text().contains("light"), "{}", file.text());
    click_shown(&mut rt, "settings-theme-dracula");
    assert_eq!(rt.state.theme_spec, "light", "this run keeps its theme");
    assert_eq!(file.config().ui.theme, "dracula");
    click_shown(&mut rt, "settings-theme-reset");
    assert_eq!(rt.state.theme_spec, "light");
    assert_eq!(file.config().ui.theme, "dark");
}

#[test]
fn every_theme_is_a_card_with_a_diff_in_its_colours() {
    let fx = create_fixture();
    let mut state = start(&fx, &SettingsFile::missing());
    state.theme_spec = "nord".to_string();
    let mut rt = window_at(state, SettingsSection::Appearance);
    for entry in rt.state.theme_picker_entries(true) {
        let key = format!("settings-theme-{}", entry.spec);
        let (role, label, _) = accessible(&rt, &key);
        assert_eq!(role, "radio-button");
        assert!(label.starts_with(&entry.label), "{label}");
    }
    // A theme picked for this session is said, and pressing the configured one brings it back.
    assert!(rt.find("settings-theme-session").is_some());
    click_shown(&mut rt, "settings-theme-dark");
    assert_eq!(rt.state.theme_spec, "dark");
    assert!(rt.find("settings-theme-session").is_none());
}

#[test]
fn fonts_restyle_the_window_at_once_and_drive_the_next_start() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = window_at(start(&fx, &file), SettingsSection::Appearance);
    assert_eq!(rt.font_families(), ("Inter", "ui-monospace"));
    assert_eq!(text_of_key(&rt, "settings-font-code-size-value"), "12 pt");
    assert_eq!(
        text_of_key(&rt, "settings-font-code-line-height-value"),
        "1.42 (17 px)"
    );
    assert_eq!(style_of_text(&rt, "## Review notes").size, 12.0);

    for _ in 0..4 {
        click_shown(&mut rt, "settings-font-code-size-inc");
    }
    assert_eq!(text_of_key(&rt, "settings-font-code-size-value"), "14 pt");
    assert_eq!(style_of_text(&rt, "## Review notes").size, 14.0);

    // Typing a family changes nothing until it is applied; one that is not there is said.
    let family = "settings-font-code-family";
    let input = format!("{family}-input");
    retype(&mut rt, &input, "Menlo");
    assert_eq!(rt.font_families(), ("Inter", "ui-monospace"));
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.font_families(), ("Inter", "\"Menlo\", ui-monospace"));
    assert!(rt.find(&format!("{family}-hint")).is_none());
    retype(&mut rt, &input, "Georgia");
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(text_of_key(&rt, &format!("{family}-hint")).contains("monospaced"));
    retype(&mut rt, &input, "Definitely Not Installed Mono");
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(
        text_of_key(&rt, &format!("{family}-hint")).ends_with("Font not installed, using default")
    );

    // The list narrows to what is typed, and going from the field to it applies nothing.
    click_shown(&mut rt, &format!("{family}-browse"));
    retype(&mut rt, &input, "mon");
    assert!(rt.find("settings-font-code-choice-Monaco").is_some());
    assert!(rt.find("settings-font-code-choice-Menlo").is_none());
    click_shown(&mut rt, "settings-font-code-choice-Monaco");
    assert_eq!(rt.state.app_config.ui.fonts.code.family, "Monaco");
    assert_eq!(rt.font_families(), ("Inter", "\"Monaco\", ui-monospace"));

    window_key(&mut rt, Key::Escape, plain());
    rt.update(|s, _| s.close_settings());
    settle(&mut rt);
    assert_eq!(code_style(&rt).size, 14.0);
    let mut next = polled_window(start(&fx, &file));
    settle(&mut next);
    assert_eq!(code_style(&next).size, 14.0);
    assert_eq!(next.font_families(), ("Inter", "\"Monaco\", ui-monospace"));
}

#[test]
fn a_code_size_of_this_session_can_be_kept() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = polled_window(start(&fx, &file));
    window_key(&mut rt, Key::Command('+'), command());
    assert_eq!(rt.state.effective_fonts().code.size, 13.0);
    assert_eq!(rt.state.app_config.ui.fonts, FontConfig::default());
    assert!(!file.path.exists(), "the zoom keys write nothing");

    show(&mut rt, SettingsSection::Appearance);
    assert_eq!(
        text_of_key(&rt, "settings-font-code-size-session"),
        "This session shows 13 pt."
    );
    click_shown(&mut rt, "settings-font-code-size-keep");
    assert_eq!(file.config().ui.fonts.code.size, 13.0);
    assert!(rt.find("settings-font-code-size-session").is_none());

    // A size chosen here is the one that shows, whatever the session had.
    rt.update(|s, _| s.zoom_code_font(Some(4)));
    settle(&mut rt);
    click_shown(&mut rt, "settings-font-code-size-inc");
    assert_eq!(rt.state.effective_fonts().code.size, 13.5);
}

// ----- The renderer ----------------------------------------------------------------------------

#[test]
fn the_renderer_waits_for_the_next_start_and_says_so() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = window_at(start(&fx, &file), SettingsSection::Appearance);
    assert_eq!(rt.state.renderer, None);
    assert!(text_of_key(&rt, "settings-renderer-about").contains("next time GlintDiff starts"));
    assert!(rt.find("settings-renderer-note-0").is_none());
    click_shown(&mut rt, "settings-renderer-choice/segment2");
    assert!(
        file.text().contains("renderer = \"cpu\""),
        "{}",
        file.text()
    );
    assert_eq!(rt.state.app_config.ui.renderer(), Renderer::Cpu);
    // Automatic is the default, which is not written.
    click_shown(&mut rt, "settings-renderer-choice/segment0");
    assert!(!file.text().contains("renderer"), "{}", file.text());
}

#[test]
fn an_unknown_renderer_is_named_and_kept_until_another_is_chosen() {
    use crate::renderer::RendererChoice;

    let fx = create_fixture();
    let file = SettingsFile::new("[ui]\nrenderer = \"vulkan\"\n");
    let state = start(&fx, &file);
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    let status = state.status_message.clone().unwrap_or_default();
    assert!(status.contains("'vulkan'"), "{status}");
    assert!(status.contains("[ui] renderer"), "{status}");
    // This run was opened with `--renderer gpu` under `RUNE_CPU_FIRST=only`.
    let choice = RendererChoice::resolve(Some("only"), Some(Renderer::Gpu), Renderer::Auto);
    let state = state.with_renderer(choice.clone());
    let mut rt = window_at(state, SettingsSection::Appearance);
    let unknown = text_of_key(&rt, "settings-renderer-note-0");
    assert!(unknown.contains("\"vulkan\""), "{unknown}");
    let before = text_of_key(&rt, "settings-renderer-note-1");
    assert!(before.contains("RUNE_CPU_FIRST=only"), "{before}");

    // It stands in the way of no other setting.
    click_shown(&mut rt, "settings-toggle-inspector-control");
    let text = file.text();
    assert!(text.contains("renderer = \"vulkan\""), "{text}");
    assert!(text.contains("inspector_open = true"), "{text}");
    click_shown(&mut rt, "settings-renderer-choice/segment1");
    assert_eq!(rt.state.app_config.ui.renderer, "gpu");
    assert!(text_of_key(&rt, "settings-renderer-note-0").contains("RUNE_CPU_FIRST=only"));
    assert!(rt.find("settings-renderer-note-1").is_none());
    let next = rt.state.successor(fx.config.clone());
    assert_eq!(next.renderer, Some(choice));
}

// ----- The assistant ---------------------------------------------------------------------------

#[test]
fn the_assistant_s_page_asks_for_what_the_chosen_one_needs() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = window_at(start(&fx, &file), SettingsSection::Assistant);
    let shows = |rt: &Runtime<AppState>, field: &str| {
        rt.find(&format!("settings-assistant-{field}")).is_some()
    };
    assert!(shows(&rt, "backend") && shows(&rt, "help"));

    // An API: what is missing is said, and the choice is kept all the same.
    click_shown(&mut rt, "settings-assistant-backend-choice-3");
    assert!(shows(&rt, "openai-model") && shows(&rt, "openai-api-key"));
    assert!(!shows(&rt, "claude-command"));
    assert!(shows(&rt, "problem"), "the model is missing");
    retype(
        &mut rt,
        "settings-assistant-openai-api-key-input",
        "sk-raw-secret",
    );
    window_key(&mut rt, Key::Enter, plain());
    assert!(
        text_of_key(&rt, "settings-assistant-openai-api-key-refused")
            .contains("Raw keys are not accepted")
    );
    for (field, value) in [
        ("openai-api-key", "OPENROUTER_API_KEY"),
        ("openai-model", "llama3.3"),
        ("openai-base-url", "https://openrouter.ai/api/v1"),
    ] {
        retype(&mut rt, &format!("settings-assistant-{field}-input"), value);
        window_key(&mut rt, Key::Enter, plain());
        settle(&mut rt);
    }
    assert!(!shows(&rt, "problem"));
    let saved = file.config().assistant;
    assert_eq!(saved.backend, AssistantBackend::OpenAi);
    assert_eq!(saved.openai.model, "llama3.3");
    assert_eq!(
        saved.openai.api_key_env.as_deref(),
        Some("OPENROUTER_API_KEY")
    );
    assert!(!file.text().contains("sk-"), "{}", file.text());

    // Reset on one of its rows leaves the others.
    click_shown(&mut rt, "settings-assistant-openai-api-key-reset");
    let saved = file.config().assistant;
    assert_eq!(saved.openai.api_key_env, None);
    assert_eq!(saved.openai.model, "llama3.3");
}

/// The agents GlintDiff knows bring their command along. GitHub Copilot and Codex are offered
/// where GlintDiff can start them outside the repository.
#[test]
fn a_known_agent_fills_in_its_command() {
    use glintdiff_core::assistant_setup::short_choices;
    use glintdiff_core::config::{CODEX_ACP_COMMAND, COPILOT_ACP_COMMAND};

    let fx = create_fixture();
    let file = SettingsFile::new("[assistant]\nbackend = \"acp\"\n");
    let mut rt = window_at(start(&fx, &file), SettingsSection::Assistant);
    let input = SettingId::Assistant(AssistantField::AcpCommand);
    let mut agents = vec![(1, "opencode acp", "ACP · opencode")];
    if cfg!(unix) {
        assert_eq!(short_choices(AssistantField::AcpAgent).len(), 8);
        agents.push((5, COPILOT_ACP_COMMAND, "ACP · GitHub Copilot"));
        agents.push((6, CODEX_ACP_COMMAND, "ACP · Codex (ACP adapter)"));
    }
    for (at, command, summary) in agents {
        click_shown(
            &mut rt,
            &format!("settings-assistant-acp-agent-choice-{at}"),
        );
        assert_eq!(rt.state.settings.texts[&input].edit.text, command);
        assert_eq!(file.config().assistant.acp.command, command);
        assert_eq!(rt.state.app_config.assistant.summary(), summary);
        assert!(rt.find("settings-assistant-problem").is_none());
    }
    retype(
        &mut rt,
        "settings-assistant-acp-model-input",
        "gemini-4-neon",
    );
    window_key(&mut rt, Key::Enter, plain());
    assert_eq!(
        file.config().assistant.acp.model.as_deref(),
        Some("gemini-4-neon")
    );
}

#[test]
fn only_another_assistant_stops_one_that_is_answering() {
    use glintdiff_core::assistant::code_mode::AssistantMode;

    let fx = create_fixture();
    let file = SettingsFile::new(
        "[assistant]\nbackend = \"acp\"\n\n[assistant.acp]\ncommand = \"opencode acp\"\n",
    );
    let mut state = start(&fx, &file);
    let held = state
        .assistant_runners
        .runner_mut(AssistantMode::ReviewReadOnly)
        .hold_busy_for_tests();
    state.assistant_input = rune::TextEdit::new("and what about");
    state.open_settings();
    for (id, change) in [
        (
            SettingId::Theme,
            (|c| c.ui.theme = "nord".into()) as fn(&mut AppConfig),
        ),
        (SettingId::ContextLines, |c| c.diff.context_lines = 9),
        (SettingId::Assistant(AssistantField::AcpModel), |c| {
            c.assistant.acp.model = Some("small".into());
        }),
    ] {
        assert!(state.change_setting(id, change));
        assert!(!held.is_cancelled(), "{id}");
    }
    let backend = SettingId::Assistant(AssistantField::Backend);
    assert!(state.change_setting(backend, |c| {
        c.assistant.backend = AssistantBackend::ClaudeCode;
    }));
    assert!(held.is_cancelled());
    assert_eq!(state.assistant_input.text, "and what about");
    assert_eq!(
        state.status_message.as_deref(),
        Some("Stopped the agent: the assistant was changed in Settings.")
    );
}

// ----- A file that cannot be used --------------------------------------------------------------

#[test]
fn a_file_that_cannot_be_read_is_left_as_it_is_and_the_page_says_so() {
    let fx = create_fixture();
    let damaged = "[ui]\ntheme = \"nord\"\n[diff\ncontext_lines = 5\n";
    let file = SettingsFile::new(damaged);
    let mut rt = window_at(start(&fx, &file), SettingsSection::Appearance);
    assert!(rt.find(FILE_PROBLEM_KEY).is_some());
    let drawn = drawn_text(&rt);
    assert!(
        drawn.contains("What you change here applies, and lasts until GlintDiff is closed."),
        "{drawn}"
    );

    click_shown(&mut rt, "settings-theme-dracula");
    assert_eq!(rt.state.theme_spec, "dracula");
    assert_eq!(
        text_of_key(&rt, "settings-theme-failed"),
        "✗ Not saved. It lasts until GlintDiff is closed."
    );
    show(&mut rt, SettingsSection::Diff);
    click_shown(&mut rt, "settings-diff-ws-control");
    assert_eq!(file.text(), damaged);
    // Closing Settings and opening it again changes nothing about that.
    window_key(&mut rt, Key::Escape, plain());
    show(&mut rt, SettingsSection::Diff);
    assert_eq!(file.text(), damaged);
    assert!(rt.state.app_config.diff.ignore_whitespace);

    // Once it is mended it is read, and written only when that is asked for.
    std::fs::write(&file.path, damaged.replace("[diff\n", "[diff]\n")).unwrap();
    rt.update(|_, tx| tx.scroll_into_view("settings-file-retry"));
    click_shown(&mut rt, "settings-file-retry");
    assert!(rt.find(FILE_PROBLEM_KEY).is_none());
    assert_eq!(file.text(), damaged.replace("[diff\n", "[diff]\n"));
    assert_eq!(rt.state.app_config.diff.context_lines, 5);
    assert_eq!(rt.state.theme_spec, "dracula", "what was chosen is in use");
    click_shown(&mut rt, "settings-diff-ws-try-again");
    assert!(rt.find("settings-diff-ws-failed").is_none());
    show(&mut rt, SettingsSection::Appearance);
    assert!(text_of_key(&rt, "settings-theme-failed").contains("The file says nord."));
    click_shown(&mut rt, "settings-theme-use-file");
    let saved = file.config();
    assert_eq!(saved.ui.theme, "nord");
    assert_eq!(rt.state.theme_spec, "nord");
    assert!(saved.diff.ignore_whitespace);
    assert_eq!(saved.diff.context_lines, 5);
    assert_eq!(rt.state.app_config, saved);
}

/// A value elsewhere in the file that cannot be used, by the queue or by anything else, stands
/// in the way of no change that has nothing to do with it.
#[test]
fn a_problem_elsewhere_in_the_file_does_not_stop_a_change() {
    let fx = create_fixture();
    let text = "[diff]\ncontext_lines = 99\n\n[review_queue]\nrefresh_after_minutes = 0\n\n\
                [[review_queue.views]]\nname = \"Broken\"\nquery = \"milestone:done\"\n";
    let file = SettingsFile::new(text);
    let mut rt = window_at(start(&fx, &file), SettingsSection::Diff);
    click_shown(&mut rt, "settings-diff-ws-control");
    assert!(rt.find("settings-diff-ws-refused").is_none());
    let after = file.text();
    assert!(after.contains("ignore_whitespace = true"), "{after}");
    assert!(after.contains("context_lines = 99"), "{after}");
    assert!(after.contains("query = \"milestone:done\""), "{after}");

    // A change that makes a problem of its own is refused on its row.
    rt.update(|s, _| {
        assert!(!s.change_setting(SettingId::SideBySideMinCols, |c| {
            c.diff.side_by_side_min_cols = 1;
        }));
    });
    settle(&mut rt);
    assert!(rt.find("settings-sbs-cols-refused").is_some());
    assert_eq!(file.text(), after);
}

/// A Mac whose settings are still where they were kept before, under a scratch home directory.
#[cfg(unix)]
pub(super) fn mac_home(text: &str) -> (TempDir, PathBuf, ConfigPaths) {
    use glintdiff_core::config_paths::{PathEnv, Platform};
    let home = tempfile::tempdir().unwrap();
    let old = home
        .path()
        .join("Library/Application Support/glintdiff/config.toml");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    std::fs::write(&old, text).unwrap();
    let paths = ConfigPaths::from_env(&PathEnv {
        platform: Platform::MacOs,
        home: Some(home.path().to_path_buf()),
        ..PathEnv::default()
    });
    (home, old, paths)
}

#[cfg(unix)]
#[test]
fn settings_from_before_the_move_on_macos_are_used_and_the_first_change_moves_them() {
    use crate::login_env::{Failure, TIMEOUT, failure_notice};

    const NOTICE: &str = "Settings now live in ~/.config/glintdiff/config.toml; they are read \
                          from ~/Library/Application Support/glintdiff/config.toml until you \
                          change a setting (the old file is kept).";
    let old_text = "# mine\n[ui]\ntheme = \"oceanic\"\n\n[diff]\ncontext_lines = 7\n";
    let (home, old, paths) = mac_home(old_text);
    let themes = old.parent().unwrap().join("themes");
    std::fs::create_dir(&themes).unwrap();
    std::fs::write(
        themes.join("oceanic.toml"),
        "extends = \"dark\"\nlabel = \"Oceanic Deep\"\n\n[chrome]\nbg = \"#102030\"\n",
    )
    .unwrap();
    let new_file = home.path().join(".config/glintdiff/config.toml");
    let fx = create_fixture();
    let config = GuiConfig {
        cli_theme: None,
        ..fx.config.clone()
    };
    let open = || AppState::from_config_at(config.clone(), &paths, false);
    let theme_label = |s: &AppState| {
        let resolved = s.theme_registry.resolve("oceanic", true, None);
        resolved.theme.label.clone()
    };

    // A headless render says nothing in its picture; a window says where they live now.
    let headless = open();
    assert!(headless.startup_error.is_none());
    assert_eq!(headless.status_message, None);
    let state = headless.with_moved_settings_notice();
    assert_eq!(state.app_config.diff.context_lines, 7);
    assert_eq!(state.theme_spec, "oceanic");
    assert_eq!(theme_label(&state), "Oceanic Deep");
    assert_eq!(state.status_message.as_deref(), Some(NOTICE));
    assert!(!new_file.exists(), "a start writes nothing");

    // A theme that could not be loaded is still said, first; a shell that could not be read
    // takes its place, because the paths may be others with its environment.
    let warned = AppState::from_config_at(
        GuiConfig {
            cli_theme: Some("no-such-theme".to_string()),
            ..fx.config.clone()
        },
        &paths,
        false,
    );
    let warning = warned.status_message.clone().expect("a theme warning");
    assert_eq!(
        warned.with_moved_settings_notice().status_message,
        Some(format!("{warning} · {NOTICE}"))
    );
    let shell = failure_notice(
        std::ffi::OsStr::new("/bin/zsh"),
        &Failure::TimedOut(TIMEOUT),
    );
    assert_eq!(
        open()
            .with_moved_settings_notice()
            .with_startup_notice(Some(shell.clone()))
            .status_message,
        Some(shell)
    );

    // General names the file a change is written to.
    let mut rt = window_at(state, SettingsSection::General);
    assert_eq!(
        text_of_key(&rt, "settings-file-about"),
        "~/.config/glintdiff/config.toml"
    );
    assert!(rt.find("settings-file-old").is_some());
    assert!(!new_file.exists(), "opening Settings writes nothing");

    click_shown(&mut rt, "settings-toggle-terminal-mouse-control");
    let moved = "Saved settings to ~/.config/glintdiff/config.toml. The old file \
                 ~/Library/Application Support/glintdiff/config.toml was left in place and is no \
                 longer read.";
    assert_eq!(rt.state.status_message.as_deref(), Some(moved));
    assert_eq!(std::fs::read_to_string(&old).unwrap(), old_text);
    let written = std::fs::read_to_string(&new_file).unwrap();
    let changed = old_text.replace("\"oceanic\"\n", "\"oceanic\"\nterminal_mouse = false\n");
    assert_eq!(written, changed);
    assert!(rt.find("settings-file-old").is_none());

    // Said once.
    rt.update(|s, _| s.status_message = None);
    click_shown(&mut rt, "settings-toggle-terminal-mouse-control");
    assert_eq!(rt.state.status_message, None);

    // The next start reads the new file, and still finds the theme in the old folder.
    let next = open().with_moved_settings_notice();
    assert_eq!(next.app_config, rt.state.app_config);
    assert_eq!(next.status_message, None);
    assert_eq!(theme_label(&next), "Oceanic Deep");
}

#[cfg(unix)]
#[test]
fn a_change_that_cannot_be_written_says_so_on_its_row_and_lasts() {
    let old_text = "[diff]\ncontext_lines = 7\n";
    let (home, old, paths) = mac_home(old_text);
    // `~/.config` is a file: the new folder cannot be made.
    let in_the_way = home.path().join(".config");
    std::fs::write(&in_the_way, "in the way").unwrap();
    let fx = create_fixture();
    let state = AppState::from_config_at(fx.config.clone(), &paths, false);
    let mut rt = window_at(state, SettingsSection::Diff);

    click_shown(&mut rt, "settings-diff-ws-control");
    assert!(rt.state.app_config.diff.ignore_whitespace, "it applies");
    let failed = text_of_key(&rt, "settings-diff-ws-failed");
    assert!(
        failed.starts_with("✗ Not saved: cannot write ~/.config/glintdiff/config.toml: "),
        "{failed}"
    );
    assert!(failed.ends_with("It lasts until GlintDiff is closed."));
    assert!(rt.find(FILE_PROBLEM_KEY).is_none(), "the file can be read");
    assert!(rt.find("settings-diff-wrap-failed").is_none());
    assert_eq!(std::fs::read_to_string(&old).unwrap(), old_text);

    // With the way clear, the next change is written, and this one once it is asked for.
    std::fs::remove_file(&in_the_way).unwrap();
    click_shown(&mut rt, "settings-diff-wrap-control");
    assert!(rt.find("settings-diff-ws-failed").is_some());
    click_shown(&mut rt, "settings-diff-ws-try-again");
    assert!(rt.find("settings-diff-ws-failed").is_none());
    let written = AppConfig::load_from(&home.path().join(".config/glintdiff/config.toml")).unwrap();
    assert!(written.diff.ignore_whitespace && written.diff.soft_wrap);
    assert_eq!(written.diff.context_lines, 7);
}

#[test]
fn a_state_given_no_configuration_paths_reads_and_claims_none() {
    // What the other tests start from.
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    assert_eq!(state.config_paths, ConfigPaths::default());
    assert_eq!(state.app_config, AppConfig::default());
    assert_eq!(state.status_message, None);
    let mut rt = window_at(state, SettingsSection::General);
    assert!(
        text_of_key(&rt, "settings-file-about").starts_with("There is no folder"),
        "Settings names no file it would not write"
    );
    click_shown(&mut rt, "settings-toggle-terminal-mouse-control");
    assert!(!rt.state.app_config.ui.terminal_mouse, "it applies");
    let failed = text_of_key(&rt, "settings-toggle-terminal-mouse-failed");
    assert!(failed.contains("GLINTDIFF_CONFIG"), "{failed}");
    assert!(rt.find(FILE_PROBLEM_KEY).is_none());
}

// ----- What is on screen -----------------------------------------------------------------------

#[test]
fn settings_cover_home_and_the_review_and_give_them_back() {
    let fx = create_fixture();
    let mut rt = polled_window(start(&fx, &SettingsFile::missing()));
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    settle(&mut rt);
    click(&mut rt, "btn-settings");
    settle(&mut rt);
    assert!(rt.find(SETTINGS_PAGE_KEY).is_some());
    // What is behind takes no key and is not read out.
    let keys = accessible_keys(&rt);
    assert!(!keys.iter().any(|k| k == crate::focus_ui::MAIN_PANE_KEY));
    window_key(&mut rt, Key::Text("v".into()), plain());
    assert_eq!(rt.state.summary.reviewed_files, 0);
    click(&mut rt, "btn-settings");
    settle(&mut rt);
    assert!(!rt.state.settings.open);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);

    // Over Home: `Esc` goes back there, and `Q` too.
    for key in [Key::Escape, Key::Text("Q".into())] {
        rt.update(|s, _| {
            if !s.shows_home() {
                s.toggle_home();
            }
            s.open_settings();
        });
        settle(&mut rt);
        window_key(&mut rt, key, plain());
        assert!(!rt.state.settings.open);
        assert!(rt.state.shows_home());
    }
}

#[test]
fn another_repository_takes_what_is_typed_in_settings_along() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = window_at(start(&fx, &file), SettingsSection::Providers);
    rt.update(|s, _| {
        s.settings.texts.get_mut(&GITHUB_TOKEN).unwrap().edit = rune::TextEdit::new("ghp_raw");
    });
    let next = rt.state.successor(fx.config.clone());
    assert!(!next.settings.open, "it gives way to what was opened");
    assert_eq!(next.settings.texts[&GITHUB_TOKEN].edit.text, "ghp_raw");
    assert_eq!(next.app_config, rt.state.app_config);
}

#[test]
fn a_quit_applies_what_can_be_used_and_asks_about_the_rest() {
    use crate::quit_ui::QUIT_DISCARD_KEY;

    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = quit_window_runtime(start(&fx, &file));
    show(&mut rt, SettingsSection::Editor);
    let set = |rt: &mut Runtime<AppState>, id: SettingId, text: &str| {
        rt.update(|s, _| {
            s.settings.texts.get_mut(&id).unwrap().edit = rune::TextEdit::new(text);
        });
    };
    set(&mut rt, SettingId::EditorCommand, "zed {path}");
    set(&mut rt, GITHUB_TOKEN, "ghp_raw");
    assert_eq!(
        rt.request_quit(rune::QuitReason::User),
        rune::QuitResponse::Defer
    );
    frames(&mut rt);
    assert!(
        drawn_text(&rt).contains("What you typed in Settings and is not applied"),
        "{}",
        drawn_text(&rt)
    );
    assert_eq!(file.config().editor.command.as_deref(), Some("zed {path}"));
    click(&mut rt, QUIT_DISCARD_KEY);
    frames(&mut rt);
    assert_eq!(rt.take_shell_request(), Some(rune::Shell::Quit));
    assert!(!file.text().contains("ghp_"), "{}", file.text());
}

// ----- The keyboard and a narrow window --------------------------------------------------------

/// The keys of the controls a page has, in the order `Tab` reaches them.
fn tab_stops(rt: &mut Runtime<AppState>) -> Vec<String> {
    let mut stops = Vec::new();
    for _ in 0..200 {
        window_key(rt, Key::Tab, plain());
        let Some(path) = focused_element_path(rt) else {
            break;
        };
        if stops.contains(&path) {
            break;
        }
        stops.push(path);
    }
    stops
}

#[test]
fn every_control_of_every_page_is_reached_with_tab() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let config = everything_changed();
    let mut state = start(&fx, &file);
    state.settings = crate::settings::GuiSettingsState::of(&config);
    state.app_config = config;
    let mut rt = window_at(state, SettingsSection::General);
    for section in SettingsSection::ALL {
        rt.update(|s, _| s.close_settings());
        settle(&mut rt);
        show(&mut rt, section);
        let stops = tab_stops(&mut rt);
        // A group of choices is one stop, with the arrows inside it. What Settings covers is
        // inert, and Tab does not get there.
        let (covered, groups): (Vec<_>, Vec<_>) = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .filter(|e| matches!(e.role, "radiogroup" | "tablist" | "listbox"))
            .partition(|e| e.inert);
        let groups: Vec<String> = groups.into_iter().map(|e| e.path).collect();
        let outline = |path: &str| path.ends_with(crate::symbols_ui::SYMBOL_LIST_KEY);
        assert!(covered.iter().any(|e| outline(&e.path)), "{covered:?}");
        for group in covered.iter().map(|e| &e.path) {
            assert!(
                !group.contains(SETTINGS_PAGE_KEY),
                "{section:?}: {group} is on the page and inert"
            );
            assert!(
                !stops.iter().any(|stop| inside(stop, group)),
                "{section:?}: Tab reaches {group} behind the page"
            );
        }
        let missed: Vec<String> = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting && !e.inert && e.path.contains(SETTINGS_PAGE_KEY))
            .filter(|e| {
                matches!(
                    e.role,
                    "button" | "switch" | "slider" | "textbox" | "combobox" | "checkbox"
                )
            })
            .map(|e| e.path)
            .filter(|path| !groups.iter().any(|group| inside(path, group)))
            .filter(|path| {
                !stops
                    .iter()
                    .any(|stop| inside(stop, path) || inside(path, stop))
            })
            .collect();
        assert!(missed.is_empty(), "{section:?}: Tab misses {missed:?}");
        for group in groups {
            assert!(
                stops.iter().any(|stop| inside(stop, &group)),
                "{section:?}: Tab misses {group}"
            );
        }
    }
}

#[test]
fn a_setting_is_found_changed_and_reset_without_the_mouse() {
    let fx = create_fixture();
    let file = SettingsFile::missing();
    let mut rt = polled_window(start(&fx, &file));
    window_key(&mut rt, Key::Command(','), command());
    settle(&mut rt);

    // The arrows go from page to page while the keyboard is not in the rows.
    window_key(&mut rt, Key::Down, plain());
    window_key(&mut rt, Key::Text("j".into()), plain());
    assert_eq!(rt.state.settings.section, SettingsSection::Diff);
    window_key(&mut rt, Key::Up, plain());
    assert_eq!(rt.state.settings.section, SettingsSection::Appearance);

    // `/` searches; the first `Esc` clears it and stays in the field.
    window_key(&mut rt, Key::Text("/".into()), plain());
    assert!(field_has_focus(&rt, SETTINGS_SEARCH_INPUT_KEY));
    type_keys(&mut rt, "ignore white");
    assert!(rt.find("settings-diff-ws").is_some());
    window_key(&mut rt, Key::Escape, plain());
    assert!(rt.state.settings.open);
    assert!(rt.state.settings.search_query.text.is_empty());
    assert!(field_has_focus(&rt, SETTINGS_SEARCH_INPUT_KEY));
    type_keys(&mut rt, "ignore white");

    let tab_to = |rt: &mut Runtime<AppState>, key: &str| {
        for _ in 0..60 {
            if focused_element_path(rt).is_some_and(|path| path.contains(key)) {
                return;
            }
            window_key(rt, Key::Tab, plain());
        }
        panic!("Tab does not reach {key}");
    };
    tab_to(&mut rt, "settings-diff-ws-control");
    window_key(&mut rt, Key::Text(" ".into()), plain());
    settle(&mut rt);
    assert!(file.config().diff.ignore_whitespace);
    tab_to(&mut rt, "settings-diff-ws-reset");
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(!file.config().diff.ignore_whitespace);
    assert!(
        focused_element_path(&rt).is_some_and(|path| path.contains(SETTINGS_CONTENT_KEY)),
        "the keyboard stays in the rows when Reset is gone"
    );
}

/// Nothing of the page is cut off or reaches out of the window.
fn page_fits(rt: &Runtime<AppState>, when: &str) {
    let warnings = rt.overflow_warnings();
    let cut: Vec<_> = warnings
        .iter()
        .filter(|warning| warning.path.contains(SETTINGS_PAGE_KEY))
        .collect();
    assert!(cut.is_empty(), "{when}: {cut:?}");
    let width = rt.viewport.0;
    let outside: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.path.contains(SETTINGS_PAGE_KEY))
        .filter(|e| e.rect[2] > 0.0)
        .filter(|e| e.rect[0] < -0.5 || e.rect[0] + e.rect[2] > width + 0.5)
        .map(|e| e.path)
        .collect();
    assert!(outside.is_empty(), "{when}: {outside:?}");
}

#[test]
fn every_page_fits_a_narrow_window() {
    let fx = create_fixture();
    // A folder as long as one name can be, which has no place to break a line at.
    let long = "a-folder-with-a-long-name-".repeat(7);
    for long_notes in [false, true] {
        let mut state = start(&fx, &SettingsFile::missing());
        state.app_config = everything_changed();
        state.settings = crate::settings::GuiSettingsState::of(&state.app_config);
        if long_notes {
            let note = crate::settings::NotSavedNote {
                why: format!(
                    "Not saved: cannot write /work/{long}/glintdiff/config.toml: the file is \
                     read-only. It lasts until GlintDiff is closed."
                ),
                file_says: Some(format!(
                    "The file says /work/{long}/editor --wait {{path}}."
                )),
            };
            let rows = SettingsSection::ALL.map(|section| state.changed_rows(section));
            for row in rows.into_iter().flatten() {
                state.settings.failed.insert(row, note.clone());
            }
            assert!(state.settings.failed.len() > 30);
        }
        let mut rt = window_at(state, SettingsSection::General);
        for width in [760.0, 1320.0] {
            rt.viewport.0 = width;
            settle(&mut rt);
            for section in SettingsSection::ALL {
                show(&mut rt, section);
                page_fits(
                    &rt,
                    &format!("{width} {section:?}, long notes: {long_notes}"),
                );
            }
        }
    }
}

#[test]
fn every_scene_of_settings_fits_a_narrow_window() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = Runtime::new(state, view, (760.0, 820.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let mut seen = 0;
    for &(scene, setup) in crate::SCENES {
        if !scene.starts_with("settings") {
            continue;
        }
        rt.update(|s, _| setup(s));
        frames(&mut rt);
        page_fits(&rt, scene);
        seen += 1;
    }
    assert!(seen > 20, "{seen}");
}

#[test]
fn the_typed_settings_are_the_ones_with_a_field() {
    // A row's field, its Reset and its notes all go by the same name.
    let fx = create_fixture();
    let mut state = start(&fx, &SettingsFile::missing());
    state.open_settings();
    for id in text_settings() {
        assert!(state.settings.texts.contains_key(&id), "{id}");
        assert!(state.commit_setting_text(id), "{id}: nothing is typed");
        state.reset_setting_row(&RowRef::Setting(id));
    }
    assert_eq!(state.app_config, AppConfig::default());
}
