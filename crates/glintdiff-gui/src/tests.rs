//! Headless Rune verification tests for `glintdiff-gui` (`--scene` presets, dark/light themes,
//! `rune_kit::syntax` highlighting, command palette, side panel, and inline comments).

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use glintdiff_core::comment_labels::{LabelSet, SystemLabel};
use glintdiff_core::description::Description;
use glintdiff_core::focus::FocusPane;
use glintdiff_core::git::DiffTarget;
use glintdiff_core::provider_setup::{ProviderKind, SetupField};
use glintdiff_core::store::{AnchorKind, DiffSide, NewComment};
use rune::{Env, Key, KeyEvent, Mods, Runtime};
use tempfile::TempDir;

use crate::compare_ui::CompareMode;
use crate::{
    AppState, DiffLayoutMode, GuiConfig, InspectorTab, MainViewMode, SCENES, WorkspaceView,
    handle_key, view,
};
use glintdiff_core::review_threads::CommentKey;

struct Fixture {
    _dir: TempDir,
    config: GuiConfig,
}

fn create_fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join("tests")).unwrap();

    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    git(&["init", "-b", "main"]);
    std::fs::write(
        repo.join("src/pricing.rs"),
        "pub fn discount(price: i64, pct: i64) -> i64 {\n    price - (price * pct / 100)\n}\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);

    git(&["checkout", "-b", "feat/safe-discount"]);
    std::fs::write(
        repo.join("src/pricing.rs"),
        "pub fn discount(price: i64, pct: i64) -> i64 {\n    let clamped = pct.clamp(0, 100);\n    price.saturating_sub(price.saturating_mul(clamped) / 100)\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("tests/pricing_test.rs"),
        "#[test]\nfn clamps_pct() {\n    assert_eq!(100, 100);\n}\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "feat: clamp discount percentage"]);

    Fixture {
        _dir: dir,
        config: GuiConfig {
            repo_path: repo,
            cli_base: None,
            target: DiffTarget::BranchAndWorkingTree,
            cli_theme: Some("auto".into()),
            open_pr: None,
            view: WorkspaceView::Review,
        },
    }
}

/// A review of `feat/long-history` with `commits` commits after `main`, each its own second,
/// every one touching `src/pricing.rs`: more than one page of the log and of the file's
/// history.
fn long_history_fixture(commits: usize) -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let git = |args: &[&str], date: Option<&str>| {
        let mut command = Command::new("git");
        command
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com");
        if let Some(date) = date {
            command
                .env("GIT_AUTHOR_DATE", date)
                .env("GIT_COMMITTER_DATE", date);
        }
        let out = command.output().expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    git(&["init", "-b", "main"], None);
    std::fs::write(repo.join("src/pricing.rs"), "0\n").unwrap();
    git(&["add", "."], None);
    git(&["commit", "-m", "Commit 0"], None);
    git(&["checkout", "-b", "feat/long-history"], None);
    for i in 1..commits {
        std::fs::write(repo.join("src/pricing.rs"), format!("{i}\n")).unwrap();
        git(&["add", "."], None);
        let date = format!(
            "2024-06-01T{:02}:{:02}:{:02}Z",
            10 + i / 3600,
            (i / 60) % 60,
            i % 60
        );
        git(&["commit", "-m", &format!("Commit {i}")], Some(&date));
    }
    Fixture {
        _dir: dir,
        config: GuiConfig {
            repo_path: repo,
            cli_base: None,
            target: DiffTarget::BranchAndWorkingTree,
            cli_theme: Some("auto".into()),
            open_pr: None,
            view: WorkspaceView::Review,
        },
    }
}

/// The scenes of the start page. Each closes the review for good, so it cannot share a
/// runtime with the scenes of a review.
const START_PAGE_SCENES: [&str; 12] = [
    crate::START_PAGE_SCENE,
    crate::START_PAGE_RECENT_SCENE,
    crate::HOME_QUEUE_SCENE,
    crate::HOME_QUEUE_OFF_SCENE,
    crate::HOME_QUEUE_EMPTY_SCENE,
    crate::HOME_QUEUE_RATE_LIMITED_SCENE,
    crate::HOME_QUEUE_SIGNED_OUT_SCENE,
    crate::HOME_QUEUE_SAVE_VIEW_SCENE,
    crate::HOME_QUEUE_LOCAL_FIRST_SCENE,
    crate::HOME_QUEUE_SNOOZE_SCENE,
    crate::HOME_QUEUE_SNOOZED_SCENE,
    crate::HOME_QUEUE_ENRICHING_SCENE,
];

/// Every scene that shows a review. The ones left out close the review for good or hide it
/// behind the start page, so they cannot share a runtime with the others; they have their
/// own tests.
fn workspace_scenes() -> impl Iterator<Item = &'static crate::SceneDef> {
    SCENES.iter().filter(|(name, _)| {
        !START_PAGE_SCENES.contains(name)
            && *name != crate::STARTING_SCENE
            && *name != crate::HOME_SCENE
    })
}

fn runtime(state: AppState, dark: bool) -> Runtime<AppState> {
    let mut rt = Runtime::new(state, view, (1320.0, 820.0), Env::new(dark, 2.0));
    rt.frame(0.0);
    rt
}

#[test]
fn yaml_and_html_are_highlighted_in_the_diff_and_the_source_view() {
    let fx = create_fixture();
    let repo = fx.config.repo_path.clone();
    std::fs::write(
        repo.join("config.yaml"),
        "# note\nname: glintdiff\nenabled: true\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("PAGE.HTML"),
        "<html><body class=\"main\">Hi</body></html>\n",
    )
    .unwrap();

    let mut state = AppState::from_config(fx.config.clone(), false);
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);

    for path in ["config.yaml", "PAGE.HTML"] {
        state.select_file(path);
        assert!(
            state.new_highlights.iter().any(|line| !line.is_empty()),
            "expected syntax highlights in the diff of {path}"
        );
        state.open_repo_file(path, true);
        assert!(
            state.source_highlights.iter().any(|line| !line.is_empty()),
            "expected syntax highlights in the Source view of {path}"
        );
    }
}

#[test]
fn renders_all_named_scenes_in_dark_and_light_themes() {
    let fx = create_fixture();

    for dark in [true, false] {
        let state = AppState::from_config(fx.config.clone(), false);
        assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
        assert_eq!(state.entries.len(), 2);
        // Verify rune_kit::syntax produced highlights on Rust file.
        assert!(
            state.new_highlights.iter().any(|l| !l.is_empty()),
            "expected rune_kit::syntax tokens for src/pricing.rs"
        );

        let mut rt = runtime(state, dark);
        for &(scene_name, setup) in workspace_scenes() {
            rt.update(|s, _| setup(s));
            rt.frame(1.0 / 60.0);
            assert!(
                rt.find("top-toolbar").is_some(),
                "scene {scene_name} (dark={dark}) missing toolbar"
            );
            assert!(
                rt.find("diff-pane").is_some(),
                "scene {scene_name} (dark={dark}) missing diff pane"
            );
        }
    }
}

#[test]
fn interactive_review_comment_palette_and_dirty_banner() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);

    // Pre-seed a review comment to verify inline rendering and inspector rollup.
    if let Some(ws) = &state.workspace {
        ws.store
            .add_comment(&NewComment {
                session_id: ws.session.id,
                path: Some("src/pricing.rs".into()),
                anchor_kind: AnchorKind::Line,
                side: DiffSide::New,
                start_line: Some(2),
                end_line: Some(2),
                hunk_hash: None,
                label: "change".into(),
                blocking: false,
                body: "Consider returning Result for negative prices".into(),
                snippet: None,
            })
            .unwrap();
    }

    let mut state = AppState::from_config(fx.config.clone(), false);
    state.dirty_banner = true;

    let mut rt = runtime(state, true);
    assert!(rt.find("dirty-banner").is_some());
    assert!(rt.find("file-navigator").is_some());

    // Toggle inspector (`i`), toggle layout (`s`), mark reviewed (`v`), open palette (`⌘K`).
    let press = |rt: &mut Runtime<AppState>, key: Key, mods: Mods| {
        let ev = KeyEvent { key, mods };
        rt.update(|s, tx| {
            handle_key(s, &ev, tx);
        });
        rt.frame(1.0 / 60.0);
    };

    press(&mut rt, Key::Text("i".into()), Mods::default());
    assert!(rt.state.inspector_open);
    assert!(rt.find("inspector-drawer").is_some());

    press(&mut rt, Key::Text("s".into()), Mods::default());
    assert_eq!(rt.state.diff_layout, DiffLayoutMode::Unified);

    press(&mut rt, Key::Text("v".into()), Mods::default());
    assert_eq!(rt.state.summary.reviewed_files, 1);

    press(
        &mut rt,
        Key::Text("k".into()),
        Mods {
            cmd: true,
            ..Mods::default()
        },
    );
    assert!(rt.state.palette_open);
    assert!(rt.find("command-palette").is_some());

    // Verify repo directory wasn't mutated (strictly read-only invariant).
    assert!(
        Path::new(&fx.config.repo_path)
            .join("src/pricing.rs")
            .exists()
    );
}

#[test]
fn composer_submission_hunk_review_palette_commands_and_error_state() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);

    // 1. Submit a new inline review comment via composer
    state.open_composer(Some(2), Some(0));
    assert!(state.composer_open);
    state.composer_label.select("blocker");
    state.composer_body.text = "Handle negative discount inputs explicitly".to_string();
    state.submit_composer();
    assert!(!state.composer_open);
    assert_eq!(state.all_comments.len(), 1);
    assert_eq!(state.all_comments[0].label, "blocker");

    // 2. Resolve and reopen comment via human-owned actions
    let cid = state.all_comments[0].id;
    state.resolve_comment(cid);
    assert_eq!(
        state.all_comments[0].state,
        glintdiff_core::store::CommentState::Resolved
    );
    state.reopen_comment(cid);
    assert_eq!(
        state.all_comments[0].state,
        glintdiff_core::store::CommentState::Open
    );

    // 3. Toggle hunk review, whitespace mode, and full context
    state.toggle_hunk_reviewed(0);
    assert_eq!(
        state.focused.as_ref().unwrap().hunk_progress.reviewed_hunks,
        1
    );
    state.toggle_whitespace();
    assert!(state.diff_opts.ignore_whitespace);
    state.toggle_full_context();
    assert!(state.diff_opts.expand_all_context);

    // 4. Execute command palette action (Cycle Theme + Switch Diff Target)
    // Glint Black follows Glint Dark in the list of presets.
    state.execute_palette_action(crate::PaletteAction::CycleTheme);
    assert_eq!(state.theme_spec, "black");
    state.execute_palette_action(crate::PaletteAction::SetTarget(DiffTarget::CommittedOnly));
    assert_eq!(state.config.target, DiffTarget::CommittedOnly);

    let rt = runtime(state, false);
    assert!(rt.find("diff-pane").is_some());

    // 5. Non-Git directory renders graceful startup error screen without panicking
    let non_git = tempfile::tempdir().unwrap();
    let err_state = AppState::from_config(
        GuiConfig {
            repo_path: non_git.path().to_path_buf(),
            cli_base: None,
            target: DiffTarget::BranchAndWorkingTree,
            cli_theme: None,
            open_pr: None,
            view: WorkspaceView::Review,
        },
        false,
    );
    assert!(err_state.startup_error.is_some());
    let rt_err = runtime(err_state, true);
    assert!(rt_err.find("startup-error").is_some());
}

#[test]
fn pr_and_jira_inspector_and_publish_confirmation_modal() {
    use chrono::Utc;
    use glintdiff_core::providers::{
        CiCheck, IssueInfo, LinkedDocument, PrReviewThread, PrThreadComment, PullRequestInfo,
        ReviewVerdict,
    };

    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    if let Some(ws) = &state.workspace {
        ws.store
            .upsert_pr_cache(
                ws.session.id,
                &PullRequestInfo {
                    provider: "github".into(),
                    number: 55,
                    url: "https://github.com/acme/repo/pull/55".into(),
                    title: "PROJ-55: Safe discount calculation".into(),
                    body: String::new(),
                    base_ref: "main".into(),
                    head_ref: "feat/safe-discount".into(),
                    state: "open".into(),
                    checks: vec![CiCheck {
                        name: "cargo test".into(),
                        status: "completed".into(),
                        conclusion: Some("success".into()),
                        details_url: None,
                    }],
                    threads: vec![PrReviewThread {
                        id: "PRRT_55".into(),
                        path: "src/pricing.rs".into(),
                        line: Some(2),
                        side: DiffSide::New,
                        is_resolved: false,
                        comments: vec![PrThreadComment {
                            id: "PRRC_55".into(),
                            author: "reviewer".into(),
                            body: "Clamping looks great.".into(),
                            created_at: Utc::now(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    fetched_at: Utc::now(),
                    ..Default::default()
                },
            )
            .unwrap();
        ws.store
            .upsert_issue_cache(&IssueInfo {
                description_md: "Never allow negative prices.".into(),
                acceptance_criteria_md: Some("- Clamp pct to 0..=100".into()),
                linked_docs: vec![LinkedDocument {
                    title: "Pricing RFC".into(),
                    url: "https://acme.atlassian.net/wiki/pages/55".into(),
                    excerpt_md: Some("Saturating math required.".into()),
                }],
                fetched_at: Utc::now(),
                ..IssueInfo::new(
                    glintdiff_core::issues::IssueId::from_legacy(
                        "atlassian-mcp",
                        "https://acme.atlassian.net/browse/PROJ-55",
                        "PROJ-55",
                        None,
                    ),
                    "PROJ-55",
                    "atlassian-mcp",
                    "https://acme.atlassian.net/browse/PROJ-55",
                    "Clamp discount percentages",
                    glintdiff_core::issues::state::jira_state(
                        Some("indeterminate"),
                        "In Review",
                        None,
                    ),
                )
            })
            .unwrap();
    }

    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::PrAndIssues;

    let mut rt = runtime(state, true);
    assert!(rt.find("pr-jira-body").is_some());
    assert!(rt.find("pr-card").is_some());
    assert!(rt.find("pr-check-0").is_some());
    assert!(rt.find("pr-thread-0").is_some());
    assert!(rt.find("issue-card-0").is_some());
    assert!(rt.find("issue-0-doc-0").is_some());

    // Press `P` to open explicit human-confirmation publish modal, `Tab` to cycle verdict, `Esc` to cancel.
    let press = |rt: &mut Runtime<AppState>, key: Key| {
        let ev = KeyEvent {
            key,
            mods: Mods::default(),
        };
        rt.update(|s, tx| {
            handle_key(s, &ev, tx);
        });
        rt.frame(1.0 / 60.0);
    };

    press(&mut rt, Key::Text("P".into()));
    assert!(rt.state.publish_open);
    assert!(rt.find("publish-review-dialog").is_some());
    assert_eq!(rt.state.publish_verdict, ReviewVerdict::Comment);

    press(&mut rt, Key::Tab);
    assert_eq!(rt.state.publish_verdict, ReviewVerdict::Approve);

    press(&mut rt, Key::Escape);
    assert!(!rt.state.publish_open);

    // The same keys as the window delivers them, with the summary field focused: `Tab` still
    // cycles the verdict and one `Esc` closes.
    rt.on_key = Some(handle_key);
    window_key(&mut rt, Key::Text("P".into()), plain());
    assert!(rt.state.publish_open);
    assert!(field_has_focus(&rt, crate::PUBLISH_INPUT_KEY));
    window_key(&mut rt, Key::Text("ok".into()), plain());
    assert_eq!(rt.state.publish_summary.text, "ok");
    window_key(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.publish_verdict, ReviewVerdict::Approve);
    assert!(field_has_focus(&rt, crate::PUBLISH_INPUT_KEY));
    assert_eq!(rt.state.publish_summary.text, "ok");
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.publish_open);
}

#[test]
fn unified_themes_auto_detection_custom_overrides_and_live_switching() {
    use glintdiff_core::config::AppConfig;
    use glintdiff_core::theme::{BUILTIN_THEME_IDS, Rgb, ThemeRegistry};

    let fx = create_fixture();
    let themes_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        themes_dir.path().join("nordic.toml"),
        r##"
extends = "dark"
label = "Nordic Frost"

[chrome]
bg = "#2e3440"
accent = "#88c0d0"
"##,
    )
    .unwrap();

    // 1. Honor `[ui] theme = "auto"` with `cx.system_dark()` true and false.
    let mut cfg_auto = AppConfig::default();
    cfg_auto.ui.theme = "auto".to_string();
    let reg = ThemeRegistry::load(&cfg_auto, Some(themes_dir.path()));

    let mut gui_cfg = fx.config.clone();
    gui_cfg.cli_theme = None;
    let state_auto = AppState::from_config_with_app_config(gui_cfg.clone(), cfg_auto, reg, false);
    assert_eq!(state_auto.resolved_theme(true).id, "dark");
    assert_eq!(state_auto.resolved_theme(false).id, "light");

    // 2. Render every built-in preset + custom theme cleanly through headless Rune runtime.
    let mut all_ids: Vec<&str> = BUILTIN_THEME_IDS.to_vec();
    all_ids.push("nordic");
    let mut rt = runtime(state_auto, true);
    for id in &all_ids {
        rt.update(|s, _| s.set_theme(*id, true));
        let resolved = rt.state.resolved_theme(true);
        assert_eq!(resolved.id, *id);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.find("top-toolbar").is_some(),
            "theme {id} missing toolbar"
        );
        assert!(
            rt.find("diff-pane").is_some(),
            "theme {id} missing diff pane"
        );
    }

    // Verify custom Nordic theme color flowed through to resolved theme & GuiTheme.
    let nordic = rt.state.resolved_theme(true);
    assert_eq!(nordic.chrome.bg, Rgb::from_hex(0x2e3440));
    assert_eq!(nordic.label, "Nordic Frost");

    // 3. Command palette lists built-in & custom themes and live switching preserves drafts.
    rt.state.composer_body.text = "Draft comment should survive theme switch".to_string();
    rt.state.palette_query.text = "colorblind".to_string();
    let filtered = rt.state.filtered_palette_entries();
    assert!(filtered.iter().any(
        |e| matches!(&e.action, crate::PaletteAction::SelectTheme(id) if id == "colorblind-dark")
    ));
    assert!(filtered.iter().any(
        |e| matches!(&e.action, crate::PaletteAction::SelectTheme(id) if id == "colorblind-light")
    ));

    rt.state
        .execute_palette_action(crate::PaletteAction::SelectTheme(
            "high-contrast-light".into(),
        ));
    assert_eq!(rt.state.resolved_theme(true).id, "high-contrast-light");
    assert_eq!(
        rt.state.composer_body.text,
        "Draft comment should survive theme switch"
    );

    // 4. `T` shortcut cycles cleanly through available themes.
    let before = rt.state.resolved_theme(true).id;
    let ev = KeyEvent {
        key: Key::Text("T".into()),
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &ev, tx);
    });
    rt.frame(1.0 / 60.0);
    assert_ne!(rt.state.resolved_theme(true).id, before);
}

/// A repository for code navigation on branch `feat/gui-nav`: `src/app.rs` and `src/calc.rs`
/// are changed (`add_tax` on line 5 of `src/app.rs` is defined in `src/calc.rs`), and
/// `format_total` on line 7 is defined in the unchanged `src/utils.rs`.
fn code_nav_repo(repo: &Path) -> GuiConfig {
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-b", "main"]);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("src/utils.rs"),
        "/// Formats totals for display.\npub fn format_total(n: u32) -> String {\n    format!(\"${n}\")\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/a.rs"),
        "pub struct A;\nimpl A {\n    pub fn ping(&self) -> u32 { 1 }\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/b.rs"),
        "pub struct B;\nimpl B {\n    pub fn ping(&self) -> u32 { 2 }\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/app.rs"),
        "use crate::utils::format_total;\n\npub fn run() -> String {\n    format_total(1)\n}\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);

    git(&["checkout", "-b", "feat/gui-nav"]);
    std::fs::write(
        repo.join("src/calc.rs"),
        "/// Adds tax.\npub fn add_tax(x: u32) -> u32 {\n    x + 5\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/app.rs"),
        "use crate::utils::format_total;\nuse crate::calc::add_tax;\n\npub fn run(a: &A) -> String {\n    let v = add_tax(10);\n    let _ = a.ping();\n    format_total(v)\n}\n",
    )
    .unwrap();

    GuiConfig {
        repo_path: repo.to_path_buf(),
        cli_base: None,
        target: DiffTarget::BranchAndWorkingTree,
        cli_theme: None,
        open_pr: None,
        view: WorkspaceView::Review,
    }
}

#[test]
fn interactive_code_navigation_cmd_click_gd_peek_picker_and_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::from_config(code_nav_repo(dir.path()), false);
    state.select_file("src/app.rs");
    let mut rt = runtime(state, true);

    let press = |rt: &mut Runtime<AppState>, key: Key, mods: Mods| {
        let ev = KeyEvent { key, mods };
        rt.update(|s, tx| {
            handle_key(s, &ev, tx);
        });
        rt.frame(1.0 / 60.0);
    };

    // 1. Focus line 5 (`let v = add_tax(10);`) and press `gd` -> jumps to changed file `src/calc.rs:2`!
    rt.state.active_diff_cursor = Some((DiffSide::New, 5, None));
    press(&mut rt, Key::Text("g".into()), Mods::default());
    assert!(rt.state.pending_g);
    press(&mut rt, Key::Text("d".into()), Mods::default());
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/calc.rs"));
    assert_eq!(
        rt.state
            .highlighted_line
            .as_ref()
            .map(|(p, l, _)| (p.as_str(), *l)),
        Some(("src/calc.rs", 2))
    );
    assert!(rt.state.jump_history.can_go_back());

    // 2. `Ctrl-o` returns to `src/app.rs:5`; `Ctrl-i` goes forward to `src/calc.rs:2`; `Ctrl-o` back again.
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    press(&mut rt, Key::Text("o".into()), ctrl);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/app.rs"));
    assert_eq!(rt.state.active_diff_cursor.map(|(_, l, _)| l), Some(5));
    assert!(rt.state.jump_history.can_go_forward());

    press(&mut rt, Key::Text("i".into()), ctrl);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/calc.rs"));
    press(&mut rt, Key::Text("o".into()), ctrl);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/app.rs"));

    // 3. `⌘+Click` (simulated via `set_nav_modifier_held(true)` + `Link` press on `format_total` at line 7)
    //    resolves unchanged repo file `src/utils.rs:2` -> opens read-only peek modal!
    rt.update(|s, _| s.set_nav_modifier_held(true));
    rt.frame(1.0 / 60.0);
    let fmt_id = rt
        .state
        .new_identifiers
        .get(6)
        .and_then(|ids| ids.iter().find(|i| i.name == "format_total"))
        .expect("format_total identifier on line 7")
        .clone();
    let link_key = format!("n:7:{}", fmt_id.start_byte);
    let (lx, ly) = rt.find(&link_key).expect("format_total clickable link box");
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.peek_snippet.is_some());
    assert!(rt.find("peek-definition-dialog").is_some());
    assert_eq!(rt.state.peek_snippet.as_ref().unwrap().path, "src/utils.rs");

    // Close peek with Esc.
    press(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.peek_snippet.is_none());

    // 4. `K` on line 6 (`let _ = a.ping();`) opens disambiguation picker modal with A::ping & B::ping!
    rt.state.nav_modifier_held = false;
    rt.state.active_diff_cursor = Some((DiffSide::New, 6, None));
    press(&mut rt, Key::Text("K".into()), Mods::default());
    assert!(rt.state.def_picker.is_some());
    assert!(rt.find("def-picker-dialog").is_some());
    assert!(rt.state.def_picker.as_ref().unwrap().matches.len() >= 2);

    // Press Enter to open peek modal for selected match, then Esc to close.
    press(&mut rt, Key::Enter, Mods::default());
    assert!(rt.state.def_picker.is_none());
    assert!(rt.state.peek_snippet.is_some());
    press(&mut rt, Key::Escape, Mods::default());
    assert!(rt.state.peek_snippet.is_none());

    // 5. `PaletteAction::JumpToSymbol` now highlights and queues scroll to target line!
    rt.state
        .execute_palette_action(crate::PaletteAction::JumpToSymbol {
            path: "src/calc.rs".into(),
            line: 2,
        });
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/calc.rs"));
    assert_eq!(
        rt.state
            .highlighted_line
            .as_ref()
            .map(|(p, l, _)| (p.as_str(), *l)),
        Some(("src/calc.rs", 2))
    );
    assert!(rt.state.pending_scroll_key.is_some());
}

/// A runtime with the hooks of the window that matter to code navigation: its keys, and the
/// modifier input that `main.rs` gives `App::on_modifiers`.
fn window_runtime_with_modifiers(state: AppState) -> Runtime<AppState> {
    let mut rt = rune::App::new(crate::app_spec(|| unreachable!("the state is given")))
        .init(move || state)
        .on_modifiers(crate::nav_modifiers)
        .headless_runtime((1320.0, 820.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt
}

/// Holds or lets go of modifiers as the window reports them, and runs the frames that show it.
fn hold_modifiers(rt: &mut Runtime<AppState>, mods: Mods) {
    rt.physical_input(rune::PhysicalInput::Modifiers(mods));
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }
}

/// Opens the Source view of `path` with `o`, as the reader does.
fn open_source_with_o(rt: &mut Runtime<AppState>, path: &str) {
    rt.update(|s, _| s.select_file(path));
    settle(rt);
    if rt.state.main_view_mode != crate::MainViewMode::Source {
        window_key(rt, Key::Text("o".into()), plain());
        settle(rt);
    }
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(
        rt.state.source_view.as_ref().map(|sv| sv.path.as_str()),
        Some(path)
    );
}

/// Presses identifier `name` on line `line` of the Source view while the primary modifier is
/// held.
fn click_source_identifier(rt: &mut Runtime<AppState>, line: u32, name: &str) {
    let id = rt
        .state
        .new_identifiers
        .get(line as usize - 1)
        .and_then(|ids| ids.iter().find(|i| i.name == name))
        .unwrap_or_else(|| panic!("`{name}` on line {line}"))
        .clone();
    let (x, y) = rt
        .find(&format!("n:{line}:{}", id.start_byte))
        .unwrap_or_else(|| panic!("a link on `{name}` in the Source view"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

/// Presses identifier `name` on line `line` of `side` in the diff while a navigation modifier
/// is held.
fn click_diff_identifier(rt: &mut Runtime<AppState>, side: DiffSide, line: u32, name: &str) {
    let ids = match side {
        DiffSide::Old => &rt.state.old_identifiers,
        DiffSide::New => &rt.state.new_identifiers,
    };
    let id = ids
        .get(line as usize - 1)
        .and_then(|ids| ids.iter().find(|i| i.name == name))
        .unwrap_or_else(|| panic!("`{name}` on line {line} ({side:?})"))
        .clone();
    let tag = match side {
        DiffSide::Old => 'o',
        DiffSide::New => 'n',
    };
    let (x, y) = rt
        .find(&format!("{tag}:{line}:{}", id.start_byte))
        .unwrap_or_else(|| panic!("a link on `{name}` (line {line}, {side:?})"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(rt);
}

/// A right click at `(x, y)`, and the frame that leaves its menu open for
/// [`Runtime::popup_menu`]. On macOS this is what a Control-click becomes.
fn secondary_click_at(rt: &mut Runtime<AppState>, (x, y): (f32, f32)) {
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(1.0 / 60.0);
}

/// A right click on the code drawn in `rect`, at its first character.
fn secondary_click(rt: &mut Runtime<AppState>, rect: [f32; 4]) {
    secondary_click_at(rt, text_start(rect));
}

/// [`secondary_click`] on the code of a diff line.
fn secondary_click_code(
    rt: &mut Runtime<AppState>,
    layout: DiffLayoutMode,
    side: DiffSide,
    line: u32,
) {
    let rect = code_rect(rt, layout, side, line);
    secondary_click(rt, rect);
}

/// [`secondary_click`] on the code of a line of the Source view.
fn secondary_click_source(rt: &mut Runtime<AppState>, line: u32) {
    let rect = source_code_rect(rt, line);
    secondary_click(rt, rect);
}

/// The point of identifier `name` on `line` of `side`, from the link drawn for it while the
/// navigation modifier is held.
fn identifier_point(rt: &Runtime<AppState>, side: DiffSide, line: u32, name: &str) -> (f32, f32) {
    let ids = match side {
        DiffSide::Old => &rt.state.old_identifiers,
        DiffSide::New => &rt.state.new_identifiers,
    };
    let id = ids
        .get(line as usize - 1)
        .and_then(|ids| ids.iter().find(|i| i.name == name))
        .unwrap_or_else(|| panic!("`{name}` on line {line} ({side:?})"))
        .clone();
    let tag = match side {
        DiffSide::Old => 'o',
        DiffSide::New => 'n',
    };
    rt.find(&format!("{tag}:{line}:{}", id.start_byte))
        .unwrap_or_else(|| panic!("a link on `{name}` (line {line}, {side:?})"))
}

/// A right click on identifier `name` of a diff line: the links drawn while the navigation
/// modifier is held say where it is, and the modifier is let go before the click, as a reader
/// who tries a right click does.
fn secondary_click_diff_identifier(
    rt: &mut Runtime<AppState>,
    side: DiffSide,
    line: u32,
    name: &str,
) {
    hold_modifiers(
        rt,
        Mods {
            cmd: true,
            ..Mods::default()
        },
    );
    let at = identifier_point(rt, side, line, name);
    hold_modifiers(rt, Mods::default());
    secondary_click_at(rt, at);
}

/// A right click on identifier `name` of a line of the Source view.
fn secondary_click_source_identifier(rt: &mut Runtime<AppState>, line: u32, name: &str) {
    hold_modifiers(
        rt,
        Mods {
            cmd: true,
            ..Mods::default()
        },
    );
    let at = identifier_point(rt, DiffSide::New, line, name);
    hold_modifiers(rt, Mods::default());
    secondary_click_at(rt, at);
}

/// What the code's menu offers for a line of a changed file: Go to Definition and Peek
/// Definition, both naming the keys that do the same, and Copy as it was.
fn assert_code_menu_offers_navigation(rt: &mut Runtime<AppState>) {
    let menu = rt.popup_menu().expect("the code's menu");
    let go = menu
        .find("go-to-definition")
        .expect("Go to Definition in the code's menu");
    assert!(go.is_enabled());
    assert!(go.title().contains("gd"), "{}", go.title());
    #[cfg(target_os = "macos")]
    assert!(go.title().contains("⌘+Click"), "{}", go.title());
    #[cfg(not(target_os = "macos"))]
    assert!(go.title().contains("Ctrl+Click"), "{}", go.title());
    let peek = menu
        .find("peek-definition")
        .expect("Peek Definition in the code's menu");
    assert!(peek.is_enabled());
    assert!(peek.title().contains("(K)"), "{}", peek.title());
    assert!(menu.find("copy").is_some(), "Copy stays in the menu");
}

#[test]
fn cmd_click_in_the_source_view_jumps_to_a_changed_file_and_peeks_into_an_unchanged_one() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::from_config(code_nav_repo(dir.path()), false);
    let mut rt = window_runtime_with_modifiers(state);
    open_source_with_o(&mut rt, "src/app.rs");
    let primary = Mods {
        cmd: true,
        ..Mods::default()
    };

    // Nothing can be pressed until the modifier is held.
    assert!(rt.find("n:5:12").is_none());
    #[cfg(target_os = "macos")]
    {
        // A Control-click is a secondary click on macOS: Control alone links nothing.
        hold_modifiers(
            &mut rt,
            Mods {
                ctrl: true,
                ..Mods::default()
            },
        );
        assert!(!rt.state.nav_modifier_held);
    }

    // `add_tax` on line 5 is defined in `src/calc.rs`, which the review changes: a jump.
    hold_modifiers(&mut rt, primary);
    assert!(rt.state.nav_modifier_held);
    click_source_identifier(&mut rt, 5, "add_tax");
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/calc.rs"));
    assert_eq!(
        rt.state
            .highlighted_line
            .as_ref()
            .map(|(p, l, _)| (p.as_str(), *l)),
        Some(("src/calc.rs", 2))
    );
    assert!(rt.state.peek_snippet.is_none());

    // `format_total` on line 7 is defined in `src/utils.rs`, which it does not: a peek.
    hold_modifiers(&mut rt, Mods::default());
    open_source_with_o(&mut rt, "src/app.rs");
    hold_modifiers(&mut rt, primary);
    click_source_identifier(&mut rt, 7, "format_total");
    assert_eq!(
        rt.state.peek_snippet.as_ref().map(|p| p.path.as_str()),
        Some("src/utils.rs")
    );
    assert!(rt.find("peek-definition-dialog").is_some());
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/app.rs"));

    // Letting go of the modifier takes the links away again.
    window_key(&mut rt, Key::Escape, plain());
    hold_modifiers(&mut rt, Mods::default());
    assert!(!rt.state.nav_modifier_held);
    assert!(rt.find(&format!("n:7:{}", 4)).is_none());
}

#[test]
fn the_code_menu_navigates_and_peeks_in_the_split_diff() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::from_config(code_nav_repo(dir.path()), false);
    state.select_file("src/app.rs");
    let mut rt = window_runtime_with_modifiers(state);
    rt.update(|s, _| s.diff_layout = DiffLayoutMode::SideBySide);
    settle(&mut rt);

    // The keyboard starts in the file navigator; a jump from the menu moves it to the pane it
    // starts from, so `j` / `k` after the jump move there.
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    settle(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);

    // Nothing is selected: Copy is offered and disabled, as it was; `add_tax` on the added
    // line 5 can still be navigated to.
    secondary_click_diff_identifier(&mut rt, DiffSide::New, 5, "add_tax");
    assert_code_menu_offers_navigation(&mut rt);
    assert!(
        !rt.popup_menu()
            .unwrap()
            .find("copy")
            .is_some_and(|item| item.is_enabled())
    );
    rt.resolve_popup(Some("go-to-definition")).unwrap();
    settle(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/calc.rs"));
    assert_eq!(
        rt.state
            .highlighted_line
            .as_ref()
            .map(|(p, l, _)| (p.as_str(), *l)),
        Some(("src/calc.rs", 2))
    );

    // The same identifier, peeked at instead.
    rt.update(|s, _| s.select_file("src/app.rs"));
    settle(&mut rt);
    secondary_click_diff_identifier(&mut rt, DiffSide::New, 5, "add_tax");
    rt.resolve_popup(Some("peek-definition")).unwrap();
    settle(&mut rt);
    assert_eq!(
        rt.state.peek_snippet.as_ref().map(|p| p.path.as_str()),
        Some("src/calc.rs")
    );
    assert!(rt.find("peek-definition-dialog").is_some());
    window_key(&mut rt, Key::Escape, plain());
    settle(&mut rt);

    // The old side of the removed line 4: `format_total` is defined in the unchanged
    // `src/utils.rs`, so navigating to it peeks.
    secondary_click_diff_identifier(&mut rt, DiffSide::Old, 4, "format_total");
    assert_code_menu_offers_navigation(&mut rt);
    rt.resolve_popup(Some("go-to-definition")).unwrap();
    settle(&mut rt);
    assert_eq!(
        rt.state.peek_snippet.as_ref().map(|p| p.path.as_str()),
        Some("src/utils.rs")
    );
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/app.rs"));
    window_key(&mut rt, Key::Escape, plain());
    settle(&mut rt);

    // A selection still copies from the same menu, as before.
    let rect = code_rect(&rt, DiffLayoutMode::SideBySide, DiffSide::New, 5);
    drag_select(&mut rt, text_start(rect), text_end(rect));
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    secondary_click_code(&mut rt, DiffLayoutMode::SideBySide, DiffSide::New, 5);
    assert!(
        rt.popup_menu()
            .unwrap()
            .find("copy")
            .is_some_and(|item| item.is_enabled())
    );
    rt.resolve_popup(Some("copy")).unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        clipboard.text().map(|text| text.to_string()).as_deref(),
        Some("    let v = add_tax(10);")
    );
    assert_eq!(rt.state.status_message.as_deref(), Some("Copied 1 line"));
}

#[test]
fn the_code_menu_resolves_the_identifier_under_the_pointer() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::from_config(code_nav_repo(dir.path()), false);
    state.select_file("src/app.rs");
    let mut rt = window_runtime_with_modifiers(state);
    rt.update(|s, _| s.diff_layout = DiffLayoutMode::SideBySide);
    settle(&mut rt);

    // On `format_total(v)`, the right click on `v` goes to the binding on line 5 of the same
    // file; `format_total` is defined in the unchanged `src/utils.rs` and would peek instead.
    secondary_click_diff_identifier(&mut rt, DiffSide::New, 7, "v");
    assert_code_menu_offers_navigation(&mut rt);
    rt.resolve_popup(Some("go-to-definition")).unwrap();
    settle(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/app.rs"));
    assert_eq!(
        rt.state
            .highlighted_line
            .as_ref()
            .map(|(p, l, _)| (p.as_str(), *l)),
        Some(("src/app.rs", 5))
    );
    assert!(rt.state.peek_snippet.is_none());

    // The call beside it still reaches its definition in the other file.
    secondary_click_diff_identifier(&mut rt, DiffSide::New, 7, "format_total");
    assert_code_menu_offers_navigation(&mut rt);
    rt.resolve_popup(Some("peek-definition")).unwrap();
    settle(&mut rt);
    assert_eq!(
        rt.state.peek_snippet.as_ref().map(|p| p.path.as_str()),
        Some("src/utils.rs")
    );
}

#[test]
fn the_code_menu_navigates_and_peeks_in_the_unified_diff() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::from_config(code_nav_repo(dir.path()), false);
    state.select_file("src/app.rs");
    let mut rt = window_runtime_with_modifiers(state);
    rt.update(|s, _| s.diff_layout = DiffLayoutMode::Unified);
    settle(&mut rt);

    // The added line 5, on the new side: Go to Definition jumps to the changed `src/calc.rs`.
    secondary_click_diff_identifier(&mut rt, DiffSide::New, 5, "add_tax");
    assert_code_menu_offers_navigation(&mut rt);
    rt.resolve_popup(Some("go-to-definition")).unwrap();
    settle(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/calc.rs"));
    assert_eq!(
        rt.state
            .highlighted_line
            .as_ref()
            .map(|(p, l, _)| (p.as_str(), *l)),
        Some(("src/calc.rs", 2))
    );

    // The same identifier, peeked at instead.
    rt.update(|s, _| s.select_file("src/app.rs"));
    settle(&mut rt);
    secondary_click_diff_identifier(&mut rt, DiffSide::New, 5, "add_tax");
    rt.resolve_popup(Some("peek-definition")).unwrap();
    settle(&mut rt);
    assert_eq!(
        rt.state.peek_snippet.as_ref().map(|p| p.path.as_str()),
        Some("src/calc.rs")
    );
    window_key(&mut rt, Key::Escape, plain());
    settle(&mut rt);

    // The removed line 4, on the old side: `format_total` is defined in the unchanged
    // `src/utils.rs`, so navigating to it peeks.
    secondary_click_diff_identifier(&mut rt, DiffSide::Old, 4, "format_total");
    assert_code_menu_offers_navigation(&mut rt);
    rt.resolve_popup(Some("go-to-definition")).unwrap();
    settle(&mut rt);
    assert_eq!(
        rt.state.peek_snippet.as_ref().map(|p| p.path.as_str()),
        Some("src/utils.rs")
    );
    assert!(rt.state.peek_snippet.is_some());
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/app.rs"));
    window_key(&mut rt, Key::Escape, plain());
    settle(&mut rt);

    // The blank line 3 has no identifier: both items are there, and disabled.
    secondary_click_code(&mut rt, DiffLayoutMode::Unified, DiffSide::New, 3);
    let menu = rt.popup_menu().expect("the code's menu");
    assert!(
        menu.find("go-to-definition")
            .is_some_and(|item| !item.is_enabled())
    );
    assert!(
        menu.find("peek-definition")
            .is_some_and(|item| !item.is_enabled())
    );
    rt.resolve_popup(None).unwrap();
    rt.frame(1.0 / 60.0);
}

#[test]
fn the_code_menu_navigates_from_the_source_view_and_refuses_another_file() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::from_config(code_nav_repo(dir.path()), false);
    let mut rt = window_runtime_with_modifiers(state);
    open_source_with_o(&mut rt, "src/app.rs");

    // A changed file's Source view navigates.
    secondary_click_source_identifier(&mut rt, 5, "add_tax");
    assert_code_menu_offers_navigation(&mut rt);
    rt.resolve_popup(Some("go-to-definition")).unwrap();
    settle(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/calc.rs"));
    assert_eq!(
        rt.state
            .highlighted_line
            .as_ref()
            .map(|(p, l, _)| (p.as_str(), *l)),
        Some(("src/calc.rs", 2))
    );

    // Peek Definition from the menu: line 7's `format_total` lives in the unchanged
    // `src/utils.rs`.
    open_source_with_o(&mut rt, "src/app.rs");
    secondary_click_source_identifier(&mut rt, 7, "format_total");
    assert_code_menu_offers_navigation(&mut rt);
    rt.resolve_popup(Some("peek-definition")).unwrap();
    settle(&mut rt);
    assert_eq!(
        rt.state.peek_snippet.as_ref().map(|p| p.path.as_str()),
        Some("src/utils.rs")
    );
    window_key(&mut rt, Key::Escape, plain());
    settle(&mut rt);

    // A file the review does not change has no definitions to look up: the two items are
    // there, so the menu still says code navigation exists, and both are disabled.
    rt.update(|s, _| s.open_repo_file("src/utils.rs", true));
    settle(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(
        rt.state.source_view.as_ref().map(|sv| sv.path.as_str()),
        Some("src/utils.rs")
    );
    secondary_click_source(&mut rt, 2);
    let menu = rt.popup_menu().expect("the code's menu");
    assert!(
        menu.find("go-to-definition")
            .is_some_and(|item| !item.is_enabled())
    );
    assert!(
        menu.find("peek-definition")
            .is_some_and(|item| !item.is_enabled())
    );
    assert!(menu.find("copy").is_some());
    assert!(rt.resolve_popup(Some("go-to-definition")).is_err());
    rt.resolve_popup(None).unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/utils.rs"));
}

#[test]
fn a_right_click_past_the_last_glyph_takes_the_identifier_nearest_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::from_config(code_nav_repo(dir.path()), false);
    state.select_file("src/app.rs");
    let mut rt = window_runtime_with_modifiers(state);
    rt.update(|s, _| s.diff_layout = DiffLayoutMode::SideBySide);
    settle(&mut rt);

    // Line 7 is `    format_total(v)`: the right half of its last glyph lies past the text,
    // and the identifier nearest that end is `v` (bound on line 5), not the call the line
    // heuristic would have picked.
    let rect = code_rect(&rt, DiffLayoutMode::SideBySide, DiffSide::New, 7);
    secondary_click_at(&mut rt, text_end(rect));
    assert_code_menu_offers_navigation(&mut rt);
    rt.resolve_popup(Some("go-to-definition")).unwrap();
    settle(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/app.rs"));
    assert_eq!(
        rt.state
            .highlighted_line
            .as_ref()
            .map(|(p, l, _)| (p.as_str(), *l)),
        Some(("src/app.rs", 5))
    );
    assert!(rt.state.peek_snippet.is_none());
}

#[test]
fn cmd_click_in_the_diff_navigates_on_both_sides_and_layouts() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::from_config(code_nav_repo(dir.path()), false);
    state.select_file("src/app.rs");
    let mut rt = window_runtime_with_modifiers(state);
    rt.update(|s, _| s.diff_layout = DiffLayoutMode::SideBySide);
    settle(&mut rt);
    let primary = Mods {
        cmd: true,
        ..Mods::default()
    };

    // Split, new side: `add_tax` on line 5 is defined in the changed `src/calc.rs`.
    hold_modifiers(&mut rt, primary);
    assert!(rt.state.nav_modifier_held);
    click_diff_identifier(&mut rt, DiffSide::New, 5, "add_tax");
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/calc.rs"));
    assert_eq!(
        rt.state
            .highlighted_line
            .as_ref()
            .map(|(p, l, _)| (p.as_str(), *l)),
        Some(("src/calc.rs", 2))
    );

    // Split, old side: `format_total` on the removed line 4 is defined in the unchanged
    // `src/utils.rs`, so it opens the peek.
    rt.update(|s, _| s.select_file("src/app.rs"));
    settle(&mut rt);
    hold_modifiers(&mut rt, primary);
    click_diff_identifier(&mut rt, DiffSide::Old, 4, "format_total");
    assert_eq!(
        rt.state.peek_snippet.as_ref().map(|p| p.path.as_str()),
        Some("src/utils.rs")
    );
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/app.rs"));
    window_key(&mut rt, Key::Escape, plain());
    settle(&mut rt);

    // Unified, new side.
    rt.update(|s, _| s.diff_layout = DiffLayoutMode::Unified);
    settle(&mut rt);
    hold_modifiers(&mut rt, primary);
    click_diff_identifier(&mut rt, DiffSide::New, 5, "add_tax");
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/calc.rs"));

    // Unified, old side.
    rt.update(|s, _| s.select_file("src/app.rs"));
    settle(&mut rt);
    hold_modifiers(&mut rt, primary);
    click_diff_identifier(&mut rt, DiffSide::Old, 4, "format_total");
    assert_eq!(
        rt.state.peek_snippet.as_ref().map(|p| p.path.as_str()),
        Some("src/utils.rs")
    );
    assert!(rt.state.peek_snippet.is_some());
}

#[test]
fn cmd_and_ctrl_together_do_not_link_on_macos() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::from_config(code_nav_repo(dir.path()), false);
    let mut rt = window_runtime_with_modifiers(state);
    open_source_with_o(&mut rt, "src/app.rs");

    #[cfg(target_os = "macos")]
    {
        // A Control-click is a secondary click on macOS, so a click with ⌘ held too would
        // open the code's menu: no links are drawn, and the menu names the real shortcut.
        hold_modifiers(
            &mut rt,
            Mods {
                cmd: true,
                ctrl: true,
                ..Mods::default()
            },
        );
        assert!(!rt.state.nav_modifier_held);
        assert!(rt.find("n:5:12").is_none());
        secondary_click_source(&mut rt, 5);
        assert_code_menu_offers_navigation(&mut rt);
        assert!(
            rt.popup_menu()
                .unwrap()
                .find("go-to-definition")
                .unwrap()
                .title()
                .contains("⌘+Click")
        );
        rt.resolve_popup(None).unwrap();
        rt.frame(1.0 / 60.0);
    }
    #[cfg(not(target_os = "macos"))]
    {
        // Off macOS the primary modifier is Control, and `cmd` and `ctrl` are the same
        // physical key there: holding both still links, since the guard is about macOS only.
        hold_modifiers(
            &mut rt,
            Mods {
                cmd: true,
                ctrl: true,
                ..Mods::default()
            },
        );
        assert!(rt.state.nav_modifier_held);
        assert!(rt.find("n:5:12").is_some());

        // The menu names the click the platform uses.
        hold_modifiers(&mut rt, Mods::default());
        secondary_click_source(&mut rt, 5);
        let menu = rt.popup_menu().expect("the code's menu");
        assert!(
            menu.find("go-to-definition")
                .unwrap()
                .title()
                .contains("Ctrl+Click")
        );
        rt.resolve_popup(None).unwrap();
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn the_palette_runs_go_to_and_peek_definition() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::from_config(code_nav_repo(dir.path()), false);
    state.select_file("src/app.rs");
    let mut rt = window_runtime_with_modifiers(state);
    settle(&mut rt);

    // Both commands are listed with the keys that do the same.
    let entries = rt.state.filtered_palette_entries();
    let go = entries
        .iter()
        .find(|e| e.label == "Go to Definition")
        .expect("Go to Definition in the palette");
    assert_eq!(go.hint.as_deref(), Some("gd"));
    assert!(matches!(go.action, crate::PaletteAction::GoToDefinition));
    let peek = entries
        .iter()
        .find(|e| e.label == "Peek Definition")
        .expect("Peek Definition in the palette");
    assert_eq!(peek.hint.as_deref(), Some("K"));
    assert!(matches!(peek.action, crate::PaletteAction::PeekDefinition));

    // Go to Definition: `⌘K`, its name, `Enter`, from the cursor line.
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, 5, None)));
    window_key(&mut rt, Key::Command('k'), cmd());
    settle(&mut rt);
    assert!(rt.state.palette_open);
    window_key(&mut rt, Key::Text("go to definition".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.palette_query.text, "go to definition");
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/calc.rs"));
    assert_eq!(
        rt.state
            .highlighted_line
            .as_ref()
            .map(|(p, l, _)| (p.as_str(), *l)),
        Some(("src/calc.rs", 2))
    );

    // Peek Definition from line 7, whose `format_total` is in the unchanged `src/utils.rs`.
    rt.update(|s, _| s.select_file("src/app.rs"));
    settle(&mut rt);
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, 7, None)));
    window_key(&mut rt, Key::Command('k'), cmd());
    settle(&mut rt);
    window_key(&mut rt, Key::Text("peek definition".into()), plain());
    settle(&mut rt);
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(
        rt.state.peek_snippet.as_ref().map(|p| p.path.as_str()),
        Some("src/utils.rs")
    );
    assert!(rt.find("peek-definition-dialog").is_some());
}

#[test]
fn titlebar_theme_picker_about_focus_scrollbars_and_splitters() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = runtime(state, true);

    // 1. macOS titlebar leading chrome inset pushes GlintDiff brand badge right of traffic lights.
    let before_badge = rt.find("brand-badge").expect("brand badge before inset");
    rt.set_titlebar_inset(78.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0);
    let badge_pos = rt.find("brand-badge").expect("brand badge");
    assert!(
        badge_pos.0 >= before_badge.0 + 78.0,
        "expected brand badge to shift right by chrome inset (before={}, after={})",
        before_badge.0,
        badge_pos.0
    );

    // 2. Scrollable viewports and resizable splitters are mounted.
    assert!(rt.find("nav-splitter").is_some());
    assert!(rt.find("nav-scroll").is_some());
    assert!(rt.find("diff-scroll").is_some());
    rt.update(|s, _| s.inspector_open = true);
    rt.frame(2.0 / 60.0);
    assert!(rt.find("inspector-splitter").is_some());
    assert!(rt.find("inspector-scroll").is_some());

    // 3. Theme picker opens with grouped entries, live-previews on arrow keys, and rolls back on Esc.
    let original_theme = rt.state.theme_spec.clone();
    rt.update(|s, _| s.open_theme_picker(true));
    rt.frame(3.0 / 60.0);
    assert!(rt.find("theme-picker").is_some());
    assert!(rt.find("theme-picker-scroll").is_some());

    let down = KeyEvent {
        key: Key::Down,
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &down, tx);
    });
    rt.frame(4.0 / 60.0);
    assert_ne!(rt.state.theme_spec, original_theme);

    let esc = KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &esc, tx);
    });
    rt.frame(5.0 / 60.0);
    assert!(!rt.state.theme_picker_open);
    assert_eq!(rt.state.theme_spec, original_theme);

    // Committing a theme via Enter persists the selected theme.
    rt.update(|s, _| s.open_theme_picker(true));
    rt.update(|s, tx| {
        handle_key(s, &down, tx);
    });
    let previewed = rt.state.theme_spec.clone();
    let enter = KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &enter, tx);
    });
    rt.frame(6.0 / 60.0);
    assert!(!rt.state.theme_picker_open);
    assert_eq!(rt.state.theme_spec, previewed);

    // 4. About dialog opens cleanly with version, SHA, and repo link.
    rt.update(|s, _| s.open_about_modal());
    rt.frame(7.0 / 60.0);
    assert!(rt.find("about-dialog").is_some());
    assert!(rt.find("about-repo-link").is_some());
    rt.update(|s, tx| {
        handle_key(s, &esc, tx);
    });
    assert!(!rt.state.about_open);

    // 5. Opening command palette (`⌘K`) and comment composer (`c`) auto-focuses their text input.
    let cmd_k = KeyEvent {
        key: Key::Command('k'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    };
    rt.update(|s, tx| {
        handle_key(s, &cmd_k, tx);
    });
    rt.frame(8.0 / 60.0);
    assert!(rt.state.palette_open);
    assert!(rt.find("palette-input").is_some());
    assert!(
        rt.has_focus(),
        "expected command palette search input to be auto-focused"
    );
    rt.key(KeyEvent {
        key: Key::Text("theme".into()),
        mods: Mods::default(),
    });
    rt.frame(8.5 / 60.0);
    assert_eq!(rt.state.palette_query.text, "theme");
    rt.update(|s, tx| {
        handle_key(s, &esc, tx);
    });

    let c_key = KeyEvent {
        key: Key::Text("c".into()),
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &c_key, tx);
    });
    rt.frame(9.0 / 60.0);
    assert!(rt.state.composer_open);
    assert!(rt.find("composer-input").is_some());
    assert!(
        rt.has_focus(),
        "expected comment composer input to be auto-focused"
    );
}

/// A runtime that routes keys as the window does: the focused element sees a key first, and
/// `handle_key` gets what it leaves. Keys go in through `window_key`.
fn window_runtime(state: AppState) -> Runtime<AppState> {
    let mut rt = runtime(state, true);
    rt.on_key = Some(handle_key);
    rt
}

/// Presses a key as the window delivers it, and runs the frames that show what it did.
fn window_key(rt: &mut Runtime<AppState>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
}

fn plain() -> Mods {
    Mods::default()
}

fn shift() -> Mods {
    Mods {
        shift: true,
        ..Mods::default()
    }
}

fn ctrl() -> Mods {
    Mods {
        ctrl: true,
        ..Mods::default()
    }
}

fn command() -> Mods {
    Mods {
        cmd: true,
        ..Mods::default()
    }
}

/// Whether the keyboard focus is in the text field wrapped by the element keyed `wrapper`.
fn field_has_focus(rt: &Runtime<AppState>, wrapper: &str) -> bool {
    rt.elements()
        .into_iter()
        .any(|e| e.focused && !e.exiting && e.path.contains(wrapper))
}

/// Whether the element keyed `row` is drawn completely inside the scroll view keyed `scroll`.
fn row_is_visible(rt: &Runtime<AppState>, scroll: &str, row: &str) -> bool {
    let (Some((view, _)), Some((row, _))) = (rt.presented(scroll), rt.presented(row)) else {
        return false;
    };
    row[1] >= view[1] - 0.5 && row[1] + row[3] <= view[1] + view[3] + 0.5
}

#[test]
fn palette_keys_move_the_selection_while_the_search_field_has_focus() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));

    window_key(&mut rt, Key::Command('k'), command());
    assert!(rt.state.palette_open);
    assert!(
        field_has_focus(&rt, crate::PALETTE_INPUT_KEY),
        "the palette opens with its search field focused"
    );
    assert_eq!(rt.state.palette_index, 0);

    // Right after opening, with nothing typed.
    window_key(&mut rt, Key::Down, plain());
    assert_eq!(rt.state.palette_index, 1, "Down selects the second row");
    window_key(&mut rt, Key::Down, plain());
    assert_eq!(rt.state.palette_index, 2);
    window_key(&mut rt, Key::Up, plain());
    assert_eq!(rt.state.palette_index, 1, "Up moves back");

    window_key(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.palette_index, 2, "Tab is the next result");
    window_key(&mut rt, Key::Tab, shift());
    assert_eq!(
        rt.state.palette_index, 1,
        "Shift+Tab is the previous result"
    );

    window_key(&mut rt, Key::Text("n".into()), ctrl());
    assert_eq!(rt.state.palette_index, 2, "Ctrl+N is the next result");
    window_key(&mut rt, Key::Text("p".into()), ctrl());
    assert_eq!(rt.state.palette_index, 1, "Ctrl+P is the previous result");

    // None of that moved the keyboard away from the field or typed into it.
    assert!(field_has_focus(&rt, crate::PALETTE_INPUT_KEY));
    assert_eq!(rt.state.palette_query.text, "");

    // Typing still filters, and a changed filter starts again at the first row.
    window_key(&mut rt, Key::Text("pricing".into()), plain());
    assert_eq!(rt.state.palette_query.text, "pricing");
    assert_eq!(rt.state.palette_index, 0);
    let filtered = rt.state.filtered_palette_entries();
    assert_eq!(
        filtered
            .iter()
            .map(|e| e.label.as_str())
            .collect::<Vec<_>>(),
        ["src/pricing.rs", "tests/pricing_test.rs"]
    );

    // After a filter: the keys move through the filtered rows and stop at the last one.
    window_key(&mut rt, Key::Down, plain());
    assert_eq!(rt.state.palette_index, 1);
    window_key(&mut rt, Key::Down, plain());
    window_key(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.palette_index, 1, "the selection stops at the end");
    window_key(&mut rt, Key::Up, plain());
    assert_eq!(rt.state.palette_index, 0);
    window_key(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.palette_index, 1);
    assert!(field_has_focus(&rt, crate::PALETTE_INPUT_KEY));

    // Enter runs the selected row, not the first one.
    window_key(&mut rt, Key::Enter, plain());
    assert!(!rt.state.palette_open);
    assert_eq!(
        rt.state.selected_path.as_deref(),
        Some("tests/pricing_test.rs")
    );
}

#[test]
fn palette_selection_stays_visible_and_escape_closes_from_the_search_field() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));

    window_key(&mut rt, Key::Command('k'), command());
    let rows = rt.state.filtered_palette_entries().len();
    let last = format!("palette-row-{}", rows - 1);
    assert!(
        !row_is_visible(&rt, "palette-scroll", &last),
        "the fixture needs more rows than the palette shows at once"
    );

    // Walking past the end keeps the selection on the last row and scrolls it into view.
    for _ in 0..rows + 2 {
        window_key(&mut rt, Key::Down, plain());
    }
    assert_eq!(rt.state.palette_index, rows - 1);
    assert!(row_is_visible(&rt, "palette-scroll", &last));

    // And back up again.
    for _ in 0..rows {
        window_key(&mut rt, Key::Tab, shift());
    }
    assert_eq!(rt.state.palette_index, 0);
    assert!(row_is_visible(&rt, "palette-scroll", "palette-row-0"));

    // A changed filter selects the first row and shows it, wherever the list was scrolled to.
    for _ in 0..rows {
        window_key(&mut rt, Key::Down, plain());
    }
    window_key(&mut rt, Key::Text("e".into()), plain());
    assert_eq!(rt.state.palette_index, 0);
    assert!(rt.state.filtered_palette_entries().len() > 1);
    assert!(row_is_visible(&rt, "palette-scroll", "palette-row-0"));

    // One Escape closes the palette while the field has the keyboard.
    assert!(field_has_focus(&rt, crate::PALETTE_INPUT_KEY));
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.palette_open);

    // So does the key that opened it.
    window_key(&mut rt, Key::Command('k'), command());
    assert!(rt.state.palette_open);
    assert!(field_has_focus(&rt, crate::PALETTE_INPUT_KEY));
    window_key(&mut rt, Key::Command('k'), command());
    assert!(!rt.state.palette_open);
}

#[test]
fn list_keys_are_told_apart_from_shortcuts_on_every_platform() {
    use crate::ListKey;
    let key = |key: Key, mods: Mods| ListKey::from_event(&KeyEvent { key, mods });
    let text = |t: &str| Key::Text(t.into());

    assert_eq!(key(Key::Down, plain()), Some(ListKey::Next));
    assert_eq!(key(Key::Up, plain()), Some(ListKey::Previous));
    assert_eq!(key(Key::Tab, plain()), Some(ListKey::Next));
    assert_eq!(key(Key::Tab, shift()), Some(ListKey::Previous));
    assert_eq!(key(Key::Enter, plain()), Some(ListKey::Accept));
    assert_eq!(key(Key::Escape, plain()), Some(ListKey::Dismiss));

    // Ctrl+N / Ctrl+P as macOS sends them (Control alone, as text) and as Windows and Linux do
    // (Control is the primary modifier there, so `cmd` is set with it).
    let primary_ctrl = Mods {
        cmd: true,
        ctrl: true,
        ..Mods::default()
    };
    assert_eq!(key(text("n"), ctrl()), Some(ListKey::Next));
    assert_eq!(key(text("p"), ctrl()), Some(ListKey::Previous));
    assert_eq!(key(Key::Command('n'), primary_ctrl), Some(ListKey::Next));
    assert_eq!(
        key(Key::Command('p'), primary_ctrl),
        Some(ListKey::Previous)
    );

    // Shortcuts and typing stay what they are: ⌘N, ⌃⌘N, ⌘K / Ctrl+K, AltGr and plain letters.
    let command_key = Mods {
        cmd: true,
        logo: true,
        ..Mods::default()
    };
    let ctrl_command = Mods {
        ctrl: true,
        ..command_key
    };
    let alt_gr = Mods {
        alt: true,
        ..primary_ctrl
    };
    assert_eq!(key(Key::Command('n'), command_key), None);
    assert_eq!(key(Key::Command('n'), ctrl_command), None);
    assert_eq!(key(Key::Command('k'), command_key), None);
    assert_eq!(key(Key::Command('k'), primary_ctrl), None);
    assert_eq!(key(text("n"), alt_gr), None);
    assert_eq!(key(text("n"), plain()), None);
    assert_eq!(key(text("p"), shift()), None);

    // Arrows with a modifier are the field's own (selecting text, moving by word).
    assert_eq!(key(Key::Down, shift()), None);
    assert_eq!(key(Key::Up, command_key), None);
}

#[test]
fn composer_takes_tab_and_one_escape_from_its_field() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));

    window_key(&mut rt, Key::Text("c".into()), plain());
    assert!(rt.state.composer_open);
    assert!(field_has_focus(&rt, crate::COMPOSER_INPUT_KEY));
    window_key(&mut rt, Key::Text("needs a test".into()), plain());
    assert_eq!(rt.state.composer_body.text, "needs a test");

    // `Tab` cycles the tag and leaves the keyboard and the text where they are.
    let tag = rt.state.composer_label.label().to_string();
    window_key(&mut rt, Key::Tab, plain());
    assert_eq!(
        rt.state.composer_label.label(),
        LabelSet::system().next(&tag)
    );
    assert!(field_has_focus(&rt, crate::COMPOSER_INPUT_KEY));
    assert_eq!(rt.state.composer_body.text, "needs a test");

    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.composer_open);
}

#[test]
fn each_comment_tag_has_an_icon_of_its_own() {
    // A shape per tag, so the four differ by more than their colour.
    let names: std::collections::BTreeSet<&str> = SystemLabel::ALL
        .iter()
        .map(|&t| crate::views::tag_icon_of(t.icon()).name)
        .collect();
    assert_eq!(names.len(), SystemLabel::ALL.len());

    // So do the icons a custom label can have, and the neutral one, from each other and from
    // the system labels'.
    use glintdiff_core::comment_labels::LabelIcon;
    let all: Vec<LabelIcon> = SystemLabel::ALL
        .iter()
        .map(|t| t.icon())
        .chain(LabelIcon::CUSTOM)
        .chain([LabelIcon::Neutral])
        .collect();
    let names: std::collections::BTreeSet<&str> = all
        .iter()
        .map(|&icon| crate::views::tag_icon_of(icon).name)
        .collect();
    assert_eq!(names.len(), all.len());
}

/// A runtime on the fixture with one stored comment on the selected file, and a reply, read
/// against a clock five and a half minutes after they were written. Returns the comment's id.
fn edit_runtime(fx: &Fixture) -> (Runtime<AppState>, i64) {
    use chrono::Duration;
    use glintdiff_core::comment_time::Clock;
    use glintdiff_core::store::AuthorKind;

    let mut state = AppState::from_config(fx.config.clone(), false);
    let path = state.selected_path.clone().expect("a selected file");
    let ws = state.workspace.as_ref().unwrap();
    let written = ws
        .store
        .add_comment(&NewComment {
            session_id: ws.session.id,
            path: Some(path.clone()),
            anchor_kind: AnchorKind::File,
            side: DiffSide::New,
            start_line: None,
            end_line: None,
            hunk_hash: None,
            label: "nit".into(),
            blocking: false,
            body: "nit: spacing".into(),
            snippet: None,
        })
        .unwrap();
    let id = written.id;
    ws.store
        .add_reply(id, AuthorKind::Agent, "assistant", "Looked at it.")
        .unwrap();
    state.clock = Clock::fixed(written.created_at + Duration::seconds(330));
    state.refresh_entries();
    state.select_file(&path);
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::Comments;
    let mut rt = window_runtime(state);
    settle_frames(&mut rt);
    (rt, id)
}

#[test]
fn a_comment_is_edited_from_its_card_and_says_when_it_was_written_and_edited() {
    let fx = create_fixture();
    let (mut rt, id) = edit_runtime(&fx);
    let before = rt.state.all_comments[0].clone();

    // The card says when it was written, with the full time on hover, and so does the reply.
    let times = format!("comment-times-{id}");
    assert_eq!(text_of_key(&rt, &times), "5m ago");
    let hover = help_of_key(&rt, &times).unwrap();
    assert!(hover.starts_with("Written "), "{hover}");
    assert!(!hover.contains("Edited"), "{hover}");
    let reply = &before.replies[0];
    assert_eq!(
        text_of_key(&rt, &format!("reply-time-{}", reply.id)),
        format!("· {}", rt.state.clock.short(reply.created_at))
    );
    let reply = reply.id;
    assert!(help_of_key(&rt, &format!("reply-time-{reply}")).is_some());

    // The Edit button opens the composer on the stored label and body. The body starts with
    // `nit:`, and the space typed after it is text, not a new prefix.
    click_then_frame(&mut rt, &format!("edit-btn-{id}"));
    assert!(rt.state.composer_open);
    assert_eq!(rt.state.composer_label.label(), "nit");
    assert_eq!(rt.state.composer_body.text, "nit: spacing");
    assert!(text_of_key(&rt, "composer-title").starts_with("Edit comment on "));
    rt.state.composer_body = rune::TextEdit::new("nit:");
    window_key(&mut rt, Key::Text(" more".into()), plain());
    assert_eq!(
        (
            rt.state.composer_label.label(),
            rt.state.composer_body.text.as_str()
        ),
        ("nit", "nit: more")
    );

    // `Ctrl-B` from the field makes it block; `Tab` picks another label.
    window_key(&mut rt, Key::Text("b".into()), ctrl());
    assert!(rt.state.composer_label.blocks(&rt.state.comment_labels));
    assert_eq!(count_of_key(&rt, "composer-blocking"), 1);
    window_key(&mut rt, Key::Tab, plain());
    window_key(&mut rt, Key::Text("b".into()), ctrl());
    assert_eq!(rt.state.composer_label.label(), "comment");
    click_then_frame(&mut rt, "composer-save");
    assert!(!rt.state.composer_open);
    settle_frames(&mut rt);

    let after = rt.state.all_comments[0].clone();
    assert_eq!(
        (after.label.as_str(), after.blocking, after.body.as_str()),
        ("comment", true, "nit: more")
    );
    assert!(after.edited_at.is_some());
    // Where it is, its state and its reply are as they were.
    assert_eq!(
        (
            after.id,
            &after.path,
            after.anchor_kind,
            after.state,
            &after.replies
        ),
        (
            before.id,
            &before.path,
            before.anchor_kind,
            before.state,
            &before.replies
        )
    );
    // The edit was stored at the real time, so the clock moves on with it.
    rt.update(|s, _| {
        s.clock = glintdiff_core::comment_time::Clock::fixed(
            after.edited_at.unwrap() + chrono::Duration::seconds(330),
        )
    });
    settle_frames(&mut rt);
    let line = rt.state.clock.card_line(after.created_at, after.edited_at);
    assert!(line.ends_with(" · edited 5m ago"), "{line}");
    assert_eq!(text_of_key(&rt, &times), line);
    assert!(help_of_key(&rt, &times).unwrap().contains("\nEdited "));
}

#[test]
fn comment_cards_fold_in_the_diff_by_state_and_by_hand() {
    use glintdiff_core::store::{AuthorKind, CommentState};
    let fx = create_fixture();
    let (mut rt, id) = edit_runtime(&fx);
    let stored = |rt: &Runtime<AppState>| {
        let ws = rt.state.workspace.as_ref().unwrap();
        ws.store
            .list_comments(ws.session.id, None)
            .unwrap()
            .remove(0)
    };
    let reload = |rt: &mut Runtime<AppState>| {
        rt.update(|s, _| {
            s.refresh_entries();
            if let Some(path) = s.selected_path.clone() {
                s.select_file(&path);
            }
        });
        settle_frames(rt);
    };
    let folded = format!("comment-folded-{id}");
    let chevron = format!("fold-btn-{id}");

    // Open, an open comment's card is whole; only the card in the diff folds.
    assert_eq!(count_of_key(&rt, &chevron), 1);
    assert_eq!(count_of_key(&rt, &folded), 0);
    assert_eq!(count_of_key(&rt, &format!("inline-comment-{id}")), 2);

    // The chevron folds it, and the fold is stored; the Comments tab still shows it whole.
    click_then_frame(&mut rt, &chevron);
    assert_eq!(count_of_key(&rt, &folded), 1);
    assert_eq!(stored(&rt).fold.collapsed, Some(true));
    assert_eq!(stored(&rt).state, CommentState::Open);
    let reply = rt.state.all_comments[0].replies[0].id;
    assert_eq!(count_of_key(&rt, &format!("reply-time-{reply}")), 1);
    assert!(text_of_key(&rt, &format!("comment-first-line-{id}")).contains("nit: spacing"));
    reload(&mut rt);
    assert_eq!(count_of_key(&rt, &folded), 1, "the fold is read back");

    // A change of state puts the card back to what the state has: an addressed one folds.
    {
        let ws = rt.state.workspace.as_ref().unwrap();
        ws.store.reopen_comment(id).unwrap();
        ws.store.mark_comment_addressed(id).unwrap();
    }
    reload(&mut rt);
    assert_eq!(stored(&rt).fold.collapsed, None);
    assert_eq!(count_of_key(&rt, &folded), 1);
    assert!(text_of_key(&rt, &format!("comment-times-{id}")).ends_with(" · 1 reply"));
    assert_eq!(count_of_key(&rt, &format!("comment-new-reply-{id}")), 0);

    // A reply that comes after is not missed on the folded card.
    {
        let ws = rt.state.workspace.as_ref().unwrap();
        ws.store
            .add_reply(id, AuthorKind::Agent, "assistant", "Also fixed the tabs.")
            .unwrap();
    }
    reload(&mut rt);
    assert_eq!(
        text_of_key(&rt, &format!("comment-new-reply-{id}")),
        "· new reply"
    );

    // `z` on the comment in the Comments tab opens its card, and it stays addressed.
    rt.update(|s, _| {
        s.focus = FocusPane::Inspector;
        s.comment_cursor = Some(CommentKey::Local(id));
    });
    window_key(&mut rt, Key::Text("z".into()), plain());
    assert_eq!(count_of_key(&rt, &folded), 0);
    assert_eq!(stored(&rt).fold.collapsed, Some(false));
    assert_eq!(stored(&rt).state, CommentState::Addressed);

    // Resolved, it folds again.
    click_then_frame(&mut rt, &format!("resolve-btn-{id}"));
    settle_frames(&mut rt);
    assert_eq!(stored(&rt).fold.collapsed, None);
    assert_eq!(count_of_key(&rt, &folded), 1);

    // `z` with no comment under the cursor says what it folds.
    rt.update(|s, _| s.comment_cursor = None);
    let comments = std::mem::take(&mut rt.state.all_comments);
    window_key(&mut rt, Key::Text("z".into()), plain());
    assert!(
        rt.state
            .status_message
            .as_deref()
            .unwrap()
            .starts_with("z folds a comment card"),
        "{:?}",
        rt.state.status_message
    );
    rt.state.all_comments = comments;
}

#[test]
fn z_folds_the_cards_drawn_under_the_cursor_row_whichever_side_they_are_on() {
    use crate::DiffLayoutMode;
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file("src/pricing.rs");
    let ws = state.workspace.as_ref().unwrap();
    let comment = |side: DiffSide, line: Option<u32>, kind: AnchorKind, body: &str| {
        ws.store
            .add_comment(&NewComment {
                session_id: ws.session.id,
                path: Some("src/pricing.rs".into()),
                anchor_kind: kind,
                side,
                start_line: line,
                end_line: line,
                hunk_hash: None,
                label: "question".into(),
                blocking: false,
                body: body.into(),
                snippet: None,
            })
            .unwrap()
            .id
    };
    // Line 2 of the old side is deleted, beside the added line 2 of the new side: in the
    // Split layout both are one row, and the cursor rests on the new side of it.
    let deleted = comment(DiffSide::Old, Some(2), AnchorKind::Line, "Why did this go?");
    let elsewhere = comment(DiffSide::New, Some(3), AnchorKind::Line, "And this one?");
    state.refresh_entries();
    state.select_file("src/pricing.rs");
    state.diff_layout = DiffLayoutMode::SideBySide;
    state.main_rows_changed();
    let mut rt = window_runtime(state);
    settle_frames(&mut rt);
    rt.update(|s, _| {
        s.focus = FocusPane::Diff;
        s.active_diff_cursor = Some((DiffSide::New, 2, None));
    });
    settle_frames(&mut rt);
    assert_eq!(count_of_key(&rt, &format!("comment-folded-{deleted}")), 0);

    window_key(&mut rt, Key::Text("z".into()), plain());
    assert_eq!(
        count_of_key(&rt, &format!("comment-folded-{deleted}")),
        1,
        "{:?}",
        rt.state.status_message
    );
    // The card under another line stays as it was.
    assert_eq!(count_of_key(&rt, &format!("comment-folded-{elsewhere}")), 0);
    // A second `z` opens it again.
    window_key(&mut rt, Key::Text("z".into()), plain());
    assert_eq!(count_of_key(&rt, &format!("comment-folded-{deleted}")), 0);
}

#[test]
fn a_card_that_folds_above_the_reading_line_does_not_move_the_line() {
    let fx = create_rows_fixture(0);
    // The window's keys go to `handle_key`, as in the app.
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file(LONG);
    let mut rt = window_runtime(state);
    settle_frames(&mut rt);
    let line = LONG_EDITS[0] as u32;
    let id = {
        let ws = rt.state.workspace.as_ref().unwrap();
        ws.store
            .add_comment(&NewComment {
                session_id: ws.session.id,
                path: Some(LONG.into()),
                anchor_kind: AnchorKind::Line,
                side: DiffSide::New,
                start_line: Some(line),
                end_line: Some(line),
                hunk_hash: None,
                label: "change".into(),
                blocking: false,
                body: "First line.\n\nA second paragraph.\n\nAnd a third one, so the card \
                       is a good deal taller than its heading."
                    .into(),
                snippet: None,
            })
            .unwrap()
            .id
    };
    rt.update(|s, _| {
        s.toggle_full_context();
        s.refresh_entries();
        s.select_file(LONG);
    });
    settle_frames(&mut rt);
    let card = format!("inline-comment-{id}");
    assert_eq!(count_of_key(&rt, &format!("comment-folded-{id}")), 0);

    // The reader is on a line well below the card, with the card scrolled out of view
    // above.
    let reading = rt.state.diff_line_key(DiffSide::New, line + 40);
    let card_top = span_of_key(&rt, &card).unwrap().0;
    let pane_top = rect_of_key(&rt, rt.state.main_scroll_key())[1];
    let offset = rt.state.preview.text_scroll_offset();
    scroll_main_to(&mut rt, offset + (card_top - pane_top) + 120.0);
    let before = span_of_key(&rt, &reading)
        .expect("the reading line is in view")
        .0;
    assert!(
        span_of_key(&rt, &card).is_none_or(|(top, height)| top + height <= before),
        "the card is above the reading line"
    );

    // Folded and opened by hand, the reading line stays put.
    for _ in 0..2 {
        rt.update(|s, _| s.toggle_comment_fold(id));
        settle_frames(&mut rt);
        let now = span_of_key(&rt, &reading).unwrap().0;
        assert!((now - before).abs() < 0.5, "moved from {before} to {now}");
    }

    // An agent marks the comment addressed: its card folds, and the reading line stays put.
    {
        let ws = rt.state.workspace.as_ref().unwrap();
        ws.store.mark_comment_addressed(id).unwrap();
    }
    rt.update(|s, _| {
        s.refresh_entries();
        s.select_file(LONG);
    });
    settle_frames(&mut rt);
    assert!(
        rt.state
            .all_comments
            .iter()
            .any(|c| c.id == id && glintdiff_core::comment_fold::is_folded(c))
    );
    let after = span_of_key(&rt, &reading)
        .expect("the reading line is still in view")
        .0;
    assert!(
        (after - before).abs() < 0.5,
        "moved from {before} to {after}"
    );

    // `z` on the comment's line opens it again, and the line still stays put.
    rt.update(|s, tx| {
        s.focus = FocusPane::Diff;
        s.navigate_to_target(LONG.to_string(), line, DiffSide::New, false, Some(tx))
    });
    settle_frames(&mut rt);
    let at_line = rt.state.diff_line_key(DiffSide::New, line);
    let before = span_of_key(&rt, &at_line).unwrap().0;
    window_key(&mut rt, Key::Text("z".into()), plain());
    settle_frames(&mut rt);
    assert_eq!(count_of_key(&rt, &format!("comment-folded-{id}")), 0);
    let after = span_of_key(&rt, &at_line).unwrap().0;
    assert!(
        (after - before).abs() < 0.5,
        "moved from {before} to {after}"
    );
}

#[test]
fn the_buttons_of_a_comment_card_show_a_pointer() {
    let fx = create_fixture();
    let (mut rt, id) = edit_runtime(&fx);
    let hover = |rt: &mut Runtime<AppState>, key: &str| {
        let [x, y, w, h] = rect_of_key(rt, key);
        rt.pointer_move(x + w / 2.0, y + h / 2.0);
        rt.frame(1.0 / 60.0);
        rt.cursor()
    };
    assert_eq!(
        hover(&mut rt, &format!("edit-btn-{id}")),
        rune::Cursor::Pointer
    );
    assert_eq!(
        hover(&mut rt, &format!("resolve-btn-{id}")),
        rune::Cursor::Pointer
    );
    rt.update(|s, _| s.resolve_comment(id));
    settle_frames(&mut rt);
    assert_eq!(
        hover(&mut rt, &format!("reopen-btn-{id}")),
        rune::Cursor::Pointer
    );
}

#[test]
fn u_edits_the_comment_under_the_cursor_and_esc_leaves_it_unchanged() {
    let fx = create_fixture();
    let (mut rt, id) = edit_runtime(&fx);
    let before = rt.state.all_comments[0].clone();
    rt.update(|s, _| {
        s.focus = FocusPane::Inspector;
        s.comment_cursor = Some(CommentKey::Local(id));
    });
    settle_frames(&mut rt);
    window_key(&mut rt, Key::Text("U".into()), shift());
    assert!(rt.state.composer_open);
    assert_eq!(rt.state.composer_body.text, "nit: spacing");
    window_key(&mut rt, Key::Text(" and more".into()), plain());
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.composer_open);
    let ws = rt.state.workspace.as_ref().unwrap();
    assert_eq!(
        ws.store.list_comments(ws.session.id, None).unwrap()[0],
        before
    );

    // With no comment under the cursor, `U` says what it edits.
    rt.update(|s, _| s.comment_cursor = None);
    let comments = std::mem::take(&mut rt.state.all_comments);
    window_key(&mut rt, Key::Text("U".into()), shift());
    assert!(!rt.state.composer_open);
    assert!(
        rt.state
            .status_message
            .as_deref()
            .unwrap()
            .starts_with("U edits the comment under the cursor"),
        "{:?}",
        rt.state.status_message
    );
    rt.state.all_comments = comments;

    // A new comment after an edit is a new comment again.
    rt.update(|s, _| s.focus = FocusPane::Diff);
    window_key(&mut rt, Key::Text("c".into()), plain());
    assert!(rt.state.composer_open);
    assert!(rt.state.composer_editing.is_none());
    assert!(rt.state.composer_body.text.is_empty());
}

#[test]
fn a_comment_published_to_github_offers_no_edit_and_says_why() {
    let fx = create_fixture();
    let (mut rt, id) = edit_runtime(&fx);

    // Published while it is being edited: the edit is refused, and the composer stays open
    // with its text.
    click_then_frame(&mut rt, &format!("edit-btn-{id}"));
    window_key(&mut rt, Key::Text(" too".into()), plain());
    {
        let ws = rt.state.workspace.as_ref().unwrap();
        let comment = ws
            .store
            .list_comments(ws.session.id, None)
            .unwrap()
            .into_iter()
            .find(|c| c.id == id)
            .unwrap();
        ws.store
            .mark_comments_published(
                &[(&comment).into()],
                "https://github.com/acme/platform/pull/7",
            )
            .unwrap();
    }
    click_then_frame(&mut rt, "composer-save");
    assert!(rt.state.composer_open);
    assert_eq!(rt.state.composer_body.text, "nit: spacing too");
    assert!(
        rt.state
            .status_message
            .as_deref()
            .unwrap()
            .starts_with("Edit failed:"),
        "{:?}",
        rt.state.status_message
    );
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.composer_open);

    // The answer to a publish reads the comments again: the card says it is locked.
    rt.update(|s, _| {
        s.apply_worker_resp(crate::worker::WorkerResp::ReviewPublished {
            message: "https://github.com/acme/platform/pull/7".into(),
        })
    });
    settle_frames(&mut rt);
    assert_eq!(count_of_key(&rt, &format!("edit-btn-{id}")), 0);
    assert_eq!(
        text_of_key(&rt, &format!("comment-locked-{id}")),
        "published to GitHub"
    );

    // `U` on it opens nothing, and the status bar says why.
    rt.update(|s, _| {
        s.focus = FocusPane::Inspector;
        s.comment_cursor = Some(CommentKey::Local(id));
    });
    window_key(&mut rt, Key::Text("U".into()), shift());
    assert!(!rt.state.composer_open);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(crate::PUBLISHED_LOCK_STATUS)
    );
}

#[test]
fn composer_shows_every_system_label_and_a_click_selects_one() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));

    window_key(&mut rt, Key::Text("c".into()), plain());
    assert!(rt.state.composer_open);
    window_key(&mut rt, Key::Text("why here?".into()), plain());

    // Every tag is on screen, by its sentence-case name, in the order `Tab` cycles.
    let names: Vec<String> = SystemLabel::ALL
        .iter()
        .map(|&t| {
            text_of_key(
                &rt,
                &format!("{}-label", crate::views::composer_tag_key(t.as_str())),
            )
        })
        .collect();
    assert_eq!(names, ["Blocker", "Change", "Question", "Nit", "Comment"]);

    // The segments ease between their looks; let them land before reading them.
    let settle_tags = |rt: &mut Runtime<AppState>| {
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
    };
    // Only the selected tag is outlined, so its colour is not the only thing that tells.
    let outlined = |rt: &Runtime<AppState>| -> Vec<&str> {
        SystemLabel::ALL
            .into_iter()
            .map(SystemLabel::as_str)
            .filter(|&t| {
                let key = crate::views::composer_tag_key(t);
                rt.elements().into_iter().any(|e| {
                    !e.exiting
                        && e.key.as_deref() == Some(key.as_str())
                        && e.border_color.is_some_and(|c| c.a > 0.0)
                })
            })
            .collect()
    };
    assert_eq!(outlined(&rt), [rt.state.composer_label.label()]);

    // A click selects that tag, not the next one, and the field keeps the keyboard.
    click(&mut rt, &crate::views::composer_tag_key("nit"));
    settle_tags(&mut rt);
    assert_eq!(rt.state.composer_label.label(), "nit");
    assert_eq!(outlined(&rt), ["nit"]);
    click(&mut rt, &crate::views::composer_tag_key("question"));
    settle_tags(&mut rt);
    assert_eq!(rt.state.composer_label.label(), "question");
    window_key(&mut rt, Key::Text(" really".into()), plain());
    assert_eq!(rt.state.composer_body.text, "why here? really");

    // `Tab` cycles from there in the order of the row.
    window_key(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.composer_label.label(), "nit");
    window_key(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.composer_label.label(), "comment");
    window_key(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.composer_label.label(), "blocker");
    settle_tags(&mut rt);
    assert_eq!(outlined(&rt), ["blocker"]);

    // The card of the saved comment names the tag the same way, and its state after it.
    window_key(&mut rt, Key::Enter, plain());
    assert!(!rt.state.composer_open);
    rt.frame(1.0 / 60.0);
    let comment = rt.state.all_comments[0].clone();
    assert_eq!(comment.label, "blocker");
    assert_eq!(
        text_of_key(&rt, &format!("inline-comment-tag-{}", comment.id)),
        "Blocker"
    );
    assert_eq!(
        text_of_key(&rt, &format!("inline-comment-state-{}", comment.id)),
        "(open)"
    );

    // What a published review says is the stored name, lowercase, as a prefix.
    let request = glintdiff_core::providers::build_publish_request_from_comments(
        1,
        glintdiff_core::providers::ReviewVerdict::Comment,
        "",
        std::slice::from_ref(&comment),
        &LabelSet::system(),
    );
    let published = request
        .comments
        .iter()
        .map(|c| c.body.clone())
        .chain([request.summary_body.clone()])
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        published.contains("blocker: why here? really"),
        "{published}"
    );
}

#[test]
fn settings_search_is_cleared_by_the_first_escape_from_its_field() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));

    window_key(&mut rt, Key::Command(','), command());
    assert!(rt.state.settings.open);
    window_key(&mut rt, Key::Command('f'), command());
    assert!(field_has_focus(
        &rt,
        crate::settings::SETTINGS_SEARCH_INPUT_KEY
    ));
    window_key(&mut rt, Key::Text("font".into()), plain());
    assert_eq!(rt.state.settings.search_query.text, "font");

    // The search goes, Settings stays, and the field keeps the keyboard for the next search.
    window_key(&mut rt, Key::Escape, plain());
    assert_eq!(rt.state.settings.search_query.text, "");
    assert!(rt.state.settings.open);
    assert!(field_has_focus(
        &rt,
        crate::settings::SETTINGS_SEARCH_INPUT_KEY
    ));
    window_key(&mut rt, Key::Text("theme".into()), plain());
    assert_eq!(rt.state.settings.search_query.text, "theme");
}

#[test]
fn open_pull_request_prompt_closes_on_one_escape_from_its_field() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));

    window_key(&mut rt, Key::Text("#".into()), plain());
    assert!(rt.state.open_pr.open);
    assert!(field_has_focus(&rt, crate::OPEN_PR_INPUT_KEY));
    window_key(&mut rt, Key::Text("12".into()), plain());
    assert_eq!(rt.state.open_pr.input.text, "12");

    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.open_pr.open);
}

// ── Side panel toggles in the title bar ──────────────────────────────────────────────────────

/// An app whose settings are the defaults, whatever `config.toml` this machine has.
fn app_with_default_config(fx: &Fixture) -> AppState {
    font_app(fx, glintdiff_core::config::AppConfig::default())
}

/// Where a keyed element is drawn: `[x, y, width, height]`.
fn rect_of_key(rt: &Runtime<AppState>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("no element keyed {key:?}"))
}

/// The tooltip of a keyed element.
fn help_of_key(rt: &Runtime<AppState>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no element keyed {key:?}"))
        .help
}

/// What assistive technology is told about a keyed element: its role, its name and its states.
fn accessible(rt: &Runtime<AppState>, key: &str) -> (String, String, Vec<String>) {
    fn find<'a>(node: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
        if node["key"].as_str() == Some(key) {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, key))
    }
    let tree = rt.accessibility_json();
    let node =
        find(&tree, key).unwrap_or_else(|| panic!("{key:?} is not in the accessibility tree"));
    let states = node["states"]
        .as_array()
        .map(|states| {
            states
                .iter()
                .filter_map(|state| state.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    (
        node["role"].as_str().unwrap_or_default().to_string(),
        node["name"].as_str().unwrap_or_default().to_string(),
        states,
    )
}

#[test]
fn title_bar_icons_show_and_hide_both_side_panels() {
    use crate::panel_toggle::SidePanel;

    let nav = SidePanel::Navigator.toggle_key();
    let side = SidePanel::Inspector.toggle_key();

    let fx = create_fixture();
    let state = app_with_default_config(&fx);
    assert!(state.nav_open && !state.inspector_open);
    let mut rt = runtime(state, true);

    // One icon at each end of the bar, and no text button among the diff controls.
    assert!(rt.find("btn-inspector").is_none());
    assert!(!drawn_text(&rt).lines().any(|line| line == "Inspector"));
    let [nav_x, _, nav_w, _] = rect_of_key(&rt, nav);
    let [side_x, _, side_w, _] = rect_of_key(&rt, side);
    let toolbar = rect_of_key(&rt, "top-toolbar");
    for other in [
        "btn-start-page",
        "brand-badge",
        "mode-branch",
        "btn-layout",
        "btn-ws",
        "btn-theme",
        "btn-palette",
        "btn-settings",
    ] {
        let [x, _, w, _] = rect_of_key(&rt, other);
        assert!(
            nav_x + nav_w <= x,
            "{other} starts left of the navigator icon"
        );
        assert!(x + w <= side_x, "{other} ends right of the side panel icon");
    }
    assert!(
        nav_x - toolbar[0] < 20.0,
        "the navigator icon is at the left end"
    );
    assert!(
        toolbar[0] + toolbar[2] - (side_x + side_w) < 20.0,
        "the side panel icon is at the right end"
    );

    // Each is a named toggle button whose state and tooltip follow its panel.
    assert_eq!(
        accessible(&rt, nav),
        (
            "button".into(),
            "File navigator".into(),
            vec!["checked".into()]
        )
    );
    assert_eq!(
        accessible(&rt, side),
        (
            "button".into(),
            "Side panel".into(),
            vec!["unchecked".into()]
        )
    );
    assert_eq!(
        help_of_key(&rt, nav).as_deref(),
        Some("Hide file navigator (b)")
    );
    assert_eq!(
        help_of_key(&rt, side).as_deref(),
        Some("Show side panel (i)")
    );

    // The right icon opens and closes the side panel, and stays where it is.
    let side_closed = rect_of_key(&rt, side);
    assert!(rt.find("inspector-drawer").is_none());
    click(&mut rt, side);
    rt.frame(1.0);
    assert!(rt.state.inspector_open);
    assert!(rt.find("inspector-drawer").is_some());
    assert_eq!(accessible(&rt, side).2, ["checked"]);
    assert_eq!(
        help_of_key(&rt, side).as_deref(),
        Some("Hide side panel (i)")
    );
    assert_eq!(rect_of_key(&rt, side), side_closed);
    click(&mut rt, side);
    rt.frame(2.0);
    assert!(!rt.state.inspector_open);
    assert!(rt.find("inspector-drawer").is_none());
    assert_eq!(accessible(&rt, side).2, ["unchecked"]);

    // So does the left icon for the file navigator.
    let nav_open = rect_of_key(&rt, nav);
    assert!(rt.find("nav-splitter").is_some());
    click(&mut rt, nav);
    rt.frame(3.0);
    assert!(!rt.state.nav_open);
    assert!(rt.find("nav-splitter").is_none());
    assert_eq!(accessible(&rt, nav).2, ["unchecked"]);
    assert_eq!(
        help_of_key(&rt, nav).as_deref(),
        Some("Show file navigator (b)")
    );
    assert_eq!(rect_of_key(&rt, nav), nav_open);
    click(&mut rt, nav);
    rt.frame(4.0);
    assert!(rt.state.nav_open);
    assert!(rt.find("nav-splitter").is_some());
    // A press leaves the keyboard with the review, as the other toolbar buttons do.
    assert!(!rt.has_focus());

    // The keys still toggle the panels, and the icons follow them.
    press_key(&mut rt, "i");
    assert!(rt.state.inspector_open);
    assert_eq!(accessible(&rt, side).2, ["checked"]);
    press_key(&mut rt, "b");
    assert!(!rt.state.nav_open);
    assert_eq!(accessible(&rt, nav).2, ["unchecked"]);
    press_key(&mut rt, "i");
    press_key(&mut rt, "b");
    assert!(rt.state.nav_open && !rt.state.inspector_open);

    // `]` still switches the tab, and the command palette still has the toggle, under its
    // new name.
    let tab = rt.state.inspector_tab;
    press_key(&mut rt, "]");
    assert_ne!(rt.state.inspector_tab, tab);
    rt.update(|s, _| {
        s.open_palette();
        s.palette_query.text = "side panel".to_string();
    });
    let entries = rt.state.filtered_palette_entries();
    let entry = entries
        .iter()
        .find(|entry| matches!(entry.action, crate::PaletteAction::ToggleInspector))
        .expect("the side panel entry");
    assert_eq!(entry.label, "Toggle Side Panel");
    assert_eq!(entry.hint.as_deref(), Some("i"));
    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::ToggleInspector));
    rt.frame(5.0);
    assert!(rt.state.inspector_open);
    assert_eq!(accessible(&rt, side).2, ["checked"]);

    // The scene with both panels hidden shows both icons as closed, where they were.
    let (_, scene) = SCENES
        .iter()
        .find(|(name, _)| *name == "panels-hidden")
        .expect("the panels-hidden scene");
    rt.update(|s, _| {
        s.palette_open = false;
        scene(s);
    });
    rt.frame(6.0);
    assert!(rt.find("nav-splitter").is_none() && rt.find("inspector-drawer").is_none());
    assert!(rt.find("diff-pane").is_some());
    assert_eq!(accessible(&rt, nav).2, ["unchecked"]);
    assert_eq!(accessible(&rt, side).2, ["unchecked"]);
    assert_eq!(rect_of_key(&rt, nav), nav_open);
    assert_eq!(rect_of_key(&rt, side), side_closed);
}

#[test]
fn the_side_panel_toggles_are_disabled_on_the_start_page() {
    use crate::panel_toggle::SidePanel;

    let nav = SidePanel::Navigator.toggle_key();
    let side = SidePanel::Inspector.toggle_key();

    let fx = create_fixture();
    let mut rt = window_runtime(app_with_default_config(&fx));
    rt.update(|s, _| s.close_repository());
    settle(&mut rt);
    assert!(rt.state.shows_start_page());

    // Both toggles keep their places at the ends of the bar, drawn closed and unavailable:
    // no accent, no tooltip, and assistive technology is told they are disabled.
    let (nav_at, side_at) = (rect_of_key(&rt, nav), rect_of_key(&rt, side));
    for key in [nav, side] {
        assert_eq!(
            accessible(&rt, key).2,
            ["disabled", "unchecked"],
            "{key:?} is not a disabled, closed toggle on the start page"
        );
        assert_eq!(help_of_key(&rt, key), None, "{key:?} still has a tooltip");
    }

    // Clicking either one changes nothing and lights neither up.
    let before = (rt.state.nav_open, rt.state.inspector_open);
    for key in [nav, side] {
        click(&mut rt, key);
        rt.frame(1.0);
    }
    assert_eq!((rt.state.nav_open, rt.state.inspector_open), before);
    for key in [nav, side] {
        assert_eq!(
            accessible(&rt, key).2,
            ["disabled", "unchecked"],
            "{key:?} was toggled on the start page"
        );
    }

    // Once a repository is open they act again, from the same places.
    rt.update(|s, _| s.open_repository(fx.config.repo_path.clone()));
    settle(&mut rt);
    assert!(!rt.state.shows_start_page());
    assert_eq!(rect_of_key(&rt, nav), nav_at);
    assert_eq!(rect_of_key(&rt, side), side_at);
    assert_eq!(accessible(&rt, nav).2, ["checked"]);
    assert_eq!(accessible(&rt, side).2, ["unchecked"]);
    assert_eq!(
        help_of_key(&rt, nav).as_deref(),
        Some("Hide file navigator (b)")
    );
    click(&mut rt, side);
    rt.frame(2.0);
    assert!(rt.state.inspector_open);
}

#[test]
fn the_side_panel_icon_starts_from_the_inspector_open_setting() {
    use crate::panel_toggle::SidePanel;

    let fx = create_fixture();
    let mut config = glintdiff_core::config::AppConfig::default();
    config.ui.inspector_open = true;
    let state = font_app(&fx, config);
    assert!(state.inspector_open);
    let mut rt = runtime(state, true);
    assert!(rt.find("inspector-drawer").is_some());
    assert_eq!(
        accessible(&rt, SidePanel::Inspector.toggle_key()).2,
        ["checked"]
    );

    // Settings names the option after the panel, not after an inspector.
    rt.update(|s, _| s.open_settings());
    rt.frame(1.0);
    let shown = drawn_text(&rt);
    assert!(shown.contains("Open side panel by default"), "{shown}");
    assert!(!shown.to_lowercase().contains("inspector"), "{shown}");
}

#[test]
fn side_panel_icons_keep_clear_of_the_window_controls() {
    use crate::panel_toggle::SidePanel;

    let nav = SidePanel::Navigator.toggle_key();
    let side = SidePanel::Inspector.toggle_key();
    let fx = create_fixture();
    let mut rt = runtime(app_with_default_config(&fx), true);
    let window_width = rect_of_key(&rt, "glintdiff-root")[2];

    // macOS: the traffic lights are at the left end.
    rt.set_titlebar_inset(78.0);
    rt.frame(1.0);
    let [nav_x, _, nav_w, _] = rect_of_key(&rt, nav);
    assert!(
        nav_x >= 78.0,
        "navigator icon at {nav_x} is under the window controls"
    );
    assert!(nav_x + nav_w <= rect_of_key(&rt, "brand-badge")[0]);

    // Windows and Linux: the caption buttons are at the right end.
    let mut insets = rune::ChromeInsets::default();
    insets.trailing = 138.0;
    insets.height = 40.0;
    rt.set_titlebar_inset(0.0);
    rt.set_chrome_insets(insets);
    rt.frame(2.0);
    let [side_x, _, side_w, _] = rect_of_key(&rt, side);
    let gap = window_width - 138.0 - (side_x + side_w);
    assert!(
        gap >= 16.0,
        "side panel icon ends {gap} points before the caption buttons"
    );
    assert!(rect_of_key(&rt, "btn-settings")[0] < side_x);

    // Neither icon moves when its panel opens or closes there either.
    let before = (rect_of_key(&rt, nav), rect_of_key(&rt, side));
    rt.update(|s, _| {
        s.nav_open = !s.nav_open;
        s.inspector_open = !s.inspector_open;
    });
    rt.frame(3.0);
    assert_eq!((rect_of_key(&rt, nav), rect_of_key(&rt, side)), before);
}

#[test]
fn side_panel_icons_stay_at_the_ends_of_a_wrapped_or_narrow_toolbar() {
    use crate::panel_toggle::SidePanel;

    let nav = SidePanel::Navigator.toggle_key();
    let side = SidePanel::Inspector.toggle_key();
    let fx = create_fixture();
    let between = [
        "btn-start-page",
        "brand-badge",
        "mode-branch",
        "btn-layout",
        "btn-ws",
        "btn-theme",
        "btn-palette",
        "btn-settings",
    ];

    // Enlarged text wraps the controls onto a second line. The icons stay on the first line,
    // one at each end, and no control is drawn under or beyond them; the caption buttons
    // keep their room on every line.
    let mut large = glintdiff_core::config::AppConfig::default();
    large.ui.fonts.interface.size = 20.0;
    let mut rt = runtime(font_app(&fx, large), true);
    let mut insets = rune::ChromeInsets::default();
    insets.trailing = 138.0;
    insets.height = 40.0;
    rt.set_chrome_insets(insets);
    rt.frame(1.0);
    let window_width = rect_of_key(&rt, "glintdiff-root")[2];
    let [nav_x, nav_y, nav_w, nav_h] = rect_of_key(&rt, nav);
    let [side_x, side_y, side_w, _] = rect_of_key(&rt, side);
    let tops: Vec<f32> = between.iter().map(|key| rect_of_key(&rt, key)[1]).collect();
    assert!(
        tops.iter().any(|top| *top >= nav_y + nav_h),
        "the controls were expected to wrap: {tops:?}"
    );
    assert_eq!(side_y, nav_y, "both icons are on the first line");
    assert!(side_x + side_w <= window_width - 138.0);
    assert!(window_width - 138.0 - (side_x + side_w) < 40.0);
    for key in between {
        let [x, _, w, _] = rect_of_key(&rt, key);
        assert!(
            nav_x + nav_w <= x && x + w <= side_x,
            "{key} at {x}..{} is not between the icons",
            x + w
        );
    }

    // A window too narrow for every control cuts the controls short, not the icon: it stays
    // inside the window at the right end, and what does not fit is not drawn over it.
    let mut rt = Runtime::new(
        app_with_default_config(&fx),
        view,
        (900.0, 700.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let [side_x, _, side_w, _] = rect_of_key(&rt, side);
    assert!(
        side_x + side_w <= 900.0 - 12.0,
        "side panel icon at {side_x}"
    );
    assert!(900.0 - (side_x + side_w) < 20.0);
    let cut = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("btn-settings"))
        .expect("the Settings button");
    assert!(
        cut.visible[2] <= 0.0 || cut.visible[0] + cut.visible[2] <= side_x,
        "a control that does not fit is drawn at {:?}, over the icon at {side_x}",
        cut.visible
    );
    // A press on it reaches it, not a control cut off beneath it.
    click(&mut rt, side);
    rt.frame(1.0);
    assert!(!rt.state.palette_open && !rt.state.settings.open && !rt.state.theme_picker_open);
    assert!(rt.state.inspector_open);
}

#[test]
fn side_panel_icons_follow_the_font_size_and_the_theme() {
    use crate::panel_toggle::SidePanel;
    use glintdiff_core::theme::Theme;

    let side = SidePanel::Inspector.toggle_key();
    let fx = create_fixture();

    // The icon is as tall as a line of the toolbar's text, so the button is as tall as the
    // text buttons beside it at the default size and at a larger one.
    let mut large = glintdiff_core::config::AppConfig::default();
    large.ui.fonts.interface.size = 20.0;
    let mut heights = Vec::new();
    for config in [glintdiff_core::config::AppConfig::default(), large] {
        let rt = runtime(font_app(&fx, config), true);
        let height = rect_of_key(&rt, side)[3];
        assert_eq!(height, rect_of_key(&rt, "btn-settings")[3]);
        assert_eq!(
            rect_of_key(&rt, SidePanel::Navigator.toggle_key())[3],
            height
        );
        heights.push(height);
    }
    assert!(heights[1] > heights[0], "{heights:?}");

    // The icon is drawn in the theme's colours, and stands out from the button under it both
    // when its panel is hidden and when it is shown (WCAG's 3:1 for graphics).
    for id in ["light", "dark", "high-contrast-light", "high-contrast-dark"] {
        let chrome = Theme::builtin(id).expect("a built-in theme").chrome;
        for (state, ink, fill) in [
            ("hidden", chrome.ink_secondary, chrome.panel),
            ("shown", chrome.accent, chrome.selected_bg),
        ] {
            let ratio = ink.contrast_ratio(fill);
            assert!(ratio >= 3.0, "{id}, panel {state}: contrast {ratio}");
        }
    }
}

#[test]
fn repo_browsing_collapsible_tree_and_source_view_in_the_desktop_app() {
    let fx = create_fixture();
    // Add an unchanged file in the repo so All Files browsing can open an unchanged source buffer.
    let repo = &fx.config.repo_path;
    std::fs::write(
        repo.join("README.md"),
        "# Fixture Repo\n\nUnchanged documentation file.\n",
    )
    .unwrap();
    let out = Command::new("git")
        .args(["add", "README.md"])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success());

    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = runtime(state, true);

    // 1. Switch to All Files scope (`a`) and verify collapsible tree rows render.
    let a_key = KeyEvent {
        key: Key::Text("a".into()),
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &a_key, tx);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nav_scope, crate::NavScope::AllFiles);
    assert!(rt.state.repo_files.iter().any(|p| p == "src/pricing.rs"));
    assert!(rt.find("tree-dir-src").is_some());
    assert!(rt.find("tree-file-src/pricing.rs").is_some());

    // 2. Collapse `src` directory and verify its child row disappears while collapse state persists.
    rt.update(|s, _| s.toggle_dir_collapsed("src"));
    rt.frame(2.0 / 60.0);
    assert!(rt.find("tree-file-src/pricing.rs").is_none());
    rt.update(|s, _| s.toggle_dir_collapsed("src"));
    rt.frame(3.0 / 60.0);
    assert!(rt.find("tree-file-src/pricing.rs").is_some());

    // 3. Open Source view on a Rust file and verify full-file AST outline + `Diff` toggle.
    rt.update(|s, _| {
        s.inspector_open = true;
        s.inspector_tab = crate::InspectorTab::AstSymbols;
        s.open_repo_file("src/pricing.rs", true);
    });
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert!(rt.find("source-file-header").is_some());
    assert!(rt.find("source-scroll").is_some());
    assert!(rt.find("btn-view-diff").is_some());
    assert!(rt.find("src-ast-sym-0").is_some());

    // 4. Toggle back to Diff view with `o`.
    let o_key = KeyEvent {
        key: Key::Text("o".into()),
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &o_key, tx);
    });
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Diff);
    assert!(rt.find("diff-file-header").is_some());
}

const POINTER_1: &str = "1111111111111111111111111111111111111111";
const POINTER_2: &str = "2222222222222222222222222222222222222222";
const POINTER_3: &str = "3333333333333333333333333333333333333333";

/// Stages a submodule pointer: an index entry of mode 160000 naming a commit of another
/// repository. No submodule is cloned, and the ids exist nowhere.
fn gitlink(repo: &Path, path: &str, id: &str) {
    let info = format!("160000,{id},{path}");
    let out = Command::new("git")
        .args(["update-index", "--add", "--cacheinfo", &info])
        .current_dir(repo)
        .output()
        .expect("git");
    assert!(out.status.success(), "gitlink {path}");
}

/// A branch that bumps, adds and removes a submodule and replaces a file by one.
fn create_submodule_fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}");
    };

    git(&["init", "-b", "main"]);
    std::fs::write(repo.join("src/lib.rs"), "pub fn one() -> u8 {\n    1\n}\n").unwrap();
    std::fs::write(repo.join("tool"), "#!/bin/sh\necho tool\n").unwrap();
    git(&["add", "."]);
    gitlink(&repo, "vendor/dep", POINTER_1);
    gitlink(&repo, "vendor/gone", POINTER_1);
    git(&["commit", "-m", "initial"]);

    git(&["checkout", "-b", "feat/deps"]);
    std::fs::write(repo.join("src/lib.rs"), "pub fn one() -> u8 {\n    2\n}\n").unwrap();
    git(&["add", "src/lib.rs"]);
    gitlink(&repo, "vendor/dep", POINTER_2);
    gitlink(&repo, "vendor/new", POINTER_2);
    git(&["update-index", "--force-remove", "vendor/gone"]);
    std::fs::remove_file(repo.join("tool")).unwrap();
    git(&["update-index", "--force-remove", "tool"]);
    gitlink(&repo, "tool", POINTER_1);
    git(&["commit", "-m", "deps: bump dep, add new, drop gone"]);

    Fixture {
        _dir: dir,
        config: GuiConfig {
            repo_path: repo,
            cli_base: None,
            target: DiffTarget::BranchAndWorkingTree,
            cli_theme: Some("auto".into()),
            open_pr: None,
            view: WorkspaceView::Review,
        },
    }
}

#[test]
fn submodule_pointers_are_rows_with_a_body_and_no_file_behind_them() {
    use crate::submodule_ui::POINTER_CARD_KEY;
    use glintdiff_core::store::DerivedStatus;

    let fx = create_submodule_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    let paths: Vec<&str> = state.entries.iter().map(|e| e.stat.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "src/lib.rs",
            "tool",
            "vendor/dep",
            "vendor/gone",
            "vendor/new"
        ]
    );
    let mut rt = window_runtime(state);

    // One navigator row per submodule under "Config & Build", each with its short commit
    // ids where a file has its line counts. The file a submodule replaced has both.
    let screen = drawn_text(&rt);
    assert!(screen.contains("Config & Build (3)"), "{screen}");
    for row in [
        "file-row-vendor/dep",
        "file-row-vendor/gone",
        "file-row-vendor/new",
    ] {
        assert!(rt.find(row).is_some(), "{row}");
    }
    assert!(
        screen.contains("S\nvendor/dep\n1111111..2222222"),
        "{screen}"
    );
    assert!(screen.contains("S\nvendor/gone\n-1111111"), "{screen}");
    assert!(screen.contains("S\nvendor/new\n+2222222"), "{screen}");
    assert!(screen.contains("D\ntool\n+0\n-2\n+1111111"), "{screen}");
    assert!(screen.contains("M\nsrc/lib.rs\n+1\n-1"), "{screen}");

    // The body of a pointer row: what happened, the path and both commit ids in full.
    click(&mut rt, "file-row-vendor/dep");
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| assert!(s.shows_submodule_pointer()));
    assert!(rt.find(POINTER_CARD_KEY).is_some());
    let screen = drawn_text(&rt);
    assert!(
        screen.contains("Submodule bumped 1111111..2222222"),
        "{screen}"
    );
    assert!(screen.contains(&format!("Was\n{POINTER_1}")), "{screen}");
    assert!(screen.contains(&format!("Now\n{POINTER_2}")), "{screen}");
    assert!(screen.contains("Only the pointer is shown."), "{screen}");
    assert!(rt.find("hunk-hdr-0").is_none());
    // Nothing in the header needs a file: no Source, Full File, Preview or Editor.
    for absent in ["btn-view-source", "btn-full-ctx", "btn-open-editor"] {
        assert!(rt.find(absent).is_none(), "{absent}");
    }
    assert!(!screen.contains("hunks"), "{screen}");
    for present in ["btn-file-comment", "btn-mark-reviewed"] {
        assert!(rt.find(present).is_some(), "{present}");
    }

    // The keys for those actions say why nothing happens, and read nothing.
    window_key(&mut rt, Key::Text("o".into()), plain());
    rt.update(|s, _| {
        assert_eq!(s.main_view_mode, crate::MainViewMode::Diff);
        assert!(s.source_view.is_none());
        assert_eq!(
            s.status_message.as_deref(),
            Some("A submodule has no file to show: only its pointer changed.")
        );
    });
    window_key(&mut rt, Key::Text("e".into()), plain());
    rt.update(|s, _| {
        assert_eq!(
            s.status_message.as_deref(),
            Some("A submodule has no file to open in an editor.")
        );
    });
    window_key(&mut rt, Key::Text("M".into()), plain());
    rt.update(|s, _| {
        assert!(!s.preview.active);
        assert_eq!(
            s.status_message.as_deref(),
            Some("This file has no preview.")
        );
    });
    assert!(rt.find(POINTER_CARD_KEY).is_some());

    // A comment on it is about the row: there is no line to anchor it to.
    rt.update(|s, _| {
        s.open_composer(None, None);
        s.composer_body.text = "Is this the release with the fix?".to_string();
        s.submit_composer();
        assert_eq!(s.all_comments.len(), 1);
        assert_eq!(s.all_comments[0].anchor_kind, AnchorKind::File);
        assert_eq!(s.all_comments[0].start_line, None);
        assert_eq!(s.all_comments[0].path.as_deref(), Some("vendor/dep"));
    });
    rt.frame(1.0 / 60.0);
    let screen = drawn_text(&rt);
    assert!(
        screen.contains("Is this the release with the fix?"),
        "{screen}"
    );
    // Once, under the card that states the pointer change.
    let (card_top, card_height) = span_of_key(&rt, POINTER_CARD_KEY).expect("the pointer card");
    let comment = format!("inline-comment-{}", rt.state.all_comments[0].id);
    let (comment_top, _) = span_of_key(&rt, &comment).expect("the comment");
    assert!(comment_top >= card_top + card_height);
    assert_eq!(count_of_key(&rt, &comment), 1);
    assert!(rt.state.diff_rows().is_empty(), "not rows of the list");

    // Marked reviewed like any row, and stale once the pointer moves again.
    let status = |s: &AppState| {
        let entry = s.entries.iter().find(|e| e.stat.path == "vendor/dep");
        entry.unwrap().status
    };
    click(&mut rt, "btn-mark-reviewed");
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        assert_eq!(status(s), DerivedStatus::Reviewed);
        assert_eq!(s.summary.reviewed_files, 1);
    });
    gitlink(&fx.config.repo_path, "vendor/dep", POINTER_3);
    rt.update(|s, _| {
        s.reload_repo();
        assert_eq!(status(s), DerivedStatus::Stale);
    });
    rt.frame(1.0 / 60.0);
    let screen = drawn_text(&rt);
    assert!(screen.contains("Stale / Flagged (1)"), "{screen}");
    assert!(
        screen.contains("Submodule bumped 1111111..3333333"),
        "{screen}"
    );
    assert!(screen.contains(&format!("Now\n{POINTER_3}")), "{screen}");

    // The file a submodule replaced is the file's row: its pointer half first, then its
    // lines, with everything a file offers.
    click(&mut rt, "file-row-tool");
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| assert!(!s.shows_submodule_pointer()));
    let screen = drawn_text(&rt);
    assert!(
        screen.contains("File deleted, submodule added at 1111111"),
        "{screen}"
    );
    assert!(screen.contains(&format!("Now\n{POINTER_1}")), "{screen}");
    assert!(!screen.contains("Only the pointer is shown."), "{screen}");
    assert!(rt.find(POINTER_CARD_KEY).is_some());
    assert!(rt.find("hunk-hdr-0").is_some());
    for present in ["btn-view-source", "btn-full-ctx"] {
        assert!(rt.find(present).is_some(), "{present}");
    }
    // What is on disk at that path is the submodule's directory: nothing for an editor.
    assert!(rt.find("btn-open-editor").is_none());
    window_key(&mut rt, Key::Text("e".into()), plain());
    rt.update(|s, _| {
        assert_eq!(
            s.status_message.as_deref(),
            Some("A submodule has no file to open in an editor.")
        );
    });
    // A file row without a pointer keeps the button.
    click(&mut rt, "file-row-src/lib.rs");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("btn-open-editor").is_some());
    assert!(rt.find(POINTER_CARD_KEY).is_none());

    // The scene for screenshots opens a row with a pointer change in both themes.
    let (_, scene) = SCENES
        .iter()
        .find(|(name, _)| *name == "submodule")
        .expect("submodule scene");
    for dark in [true, false] {
        let mut rt = runtime(AppState::from_config(fx.config.clone(), false), dark);
        rt.update(|s, _| scene(s));
        rt.frame(1.0 / 60.0);
        assert!(rt.find(POINTER_CARD_KEY).is_some(), "dark={dark}");
    }
}

// ---------------------------------------------------------------------------------------------
// File previews: rendered Markdown and images
// ---------------------------------------------------------------------------------------------

/// A solid-colour PNG of the given pixel size.
fn png_bytes(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
    let pixels: Vec<u8> = rgba
        .iter()
        .copied()
        .cycle()
        .take((width * height * 4) as usize)
        .collect();
    glintdiff_core::preview::encode_png(width, height, &pixels).unwrap()
}

const PREVIEW_GUIDE_MD: &str = "# Review guide\n\nIntro with **bold** text and a [link](NOTES.md).\n\n- [x] done\n- [ ] todo\n\n| Kind | Opens as |\n|:-----|---------:|\n| Image | Preview |\n\n```rust\nfn main() {}\n```\n\n![Logo](assets/logo.png)\n\n![Remote badge](https://example.com/badge.png)\n\n![Outside](../../outside.png)\n";

/// A repository with a changed Markdown file, a changed image (larger than any pane), an
/// added image, an SVG and a file that is named like an image but is not one.
fn create_preview_fixture() -> Fixture {
    let fx = create_fixture();
    let repo = fx.config.repo_path.clone();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} failed");
    };

    // The base branch gets the old versions, the review branch the new ones.
    git(&["checkout", "-q", "main"]);
    std::fs::create_dir_all(repo.join("assets")).unwrap();
    std::fs::write(repo.join("GUIDE.md"), "# Guide\n\nOld text.\n").unwrap();
    std::fs::write(repo.join("NOTES.md"), "# Notes\n\nUnchanged.\n").unwrap();
    std::fs::write(
        repo.join("assets/logo.png"),
        png_bytes(4, 2, [255, 0, 0, 255]),
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "docs and logo"]);

    git(&["checkout", "-q", "feat/safe-discount"]);
    git(&["merge", "-q", "main", "-m", "merge main"]);
    std::fs::write(repo.join("GUIDE.md"), PREVIEW_GUIDE_MD).unwrap();
    std::fs::write(
        repo.join("assets/logo.png"),
        png_bytes(2000, 1500, [0, 0, 255, 128]),
    )
    .unwrap();
    std::fs::write(
        repo.join("assets/new.png"),
        png_bytes(16, 16, [0, 255, 0, 255]),
    )
    .unwrap();
    std::fs::write(repo.join("assets/broken.png"), b"\0\0not really a png\0").unwrap();
    std::fs::write(
        repo.join("assets/icon.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"12\"><rect width=\"24\" height=\"12\" fill=\"#08f\"/></svg>\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "feat: docs and images"]);
    fx
}

fn press_key(rt: &mut Runtime<AppState>, key: &str) {
    let ev = KeyEvent {
        key: Key::Text(key.into()),
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &ev, tx);
    });
    rt.frame(1.0 / 60.0);
}

/// Every piece of text the frame draws, in order.
fn drawn_text(rt: &Runtime<AppState>) -> String {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.text)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn markdown_toggles_between_source_and_a_native_rendered_preview() {
    use crate::preview::PREVIEW_SCROLL_KEY;

    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file("GUIDE.md", true);
    assert!(!state.preview.active, "Markdown opens as source by default");
    let mut rt = runtime(state, true);

    // Source: the markup itself, with the toggle offered in the header.
    assert!(rt.find("source-scroll").is_some());
    assert!(rt.find("btn-toggle-preview").is_some());
    assert!(drawn_text(&rt).contains("# Review guide"));

    press_key(&mut rt, "M");
    assert!(rt.state.preview.active);
    rt.state.preview.wait_for_images();
    rt.frame(2.0 / 60.0);
    assert!(rt.find(PREVIEW_SCROLL_KEY).is_some());
    assert!(rt.find("preview-markdown").is_some());
    assert!(
        rt.find("source-scroll").is_none(),
        "the preview replaces the text"
    );
    let rendered = drawn_text(&rt);
    assert!(rendered.contains("Review guide"), "{rendered}");
    assert!(!rendered.contains("# Review guide"), "{rendered}");
    assert!(!rendered.contains("**bold**"), "{rendered}");
    assert!(rendered.contains("fn main() {}"), "{rendered}");

    // Only the image inside the repository was read; the web address and the path that
    // climbs out of the repository were left alone.
    assert_eq!(rt.state.preview.markdown_image_count(), 1);

    // The choice is remembered for the next Markdown file.
    rt.update(|s, _| s.open_repo_file("NOTES.md", true));
    rt.frame(3.0 / 60.0);
    assert!(rt.state.preview.active, "Markdown stays in preview");

    press_key(&mut rt, "M");
    assert!(!rt.state.preview.active);
    assert!(rt.find("source-scroll").is_some());
    rt.update(|s, _| s.open_repo_file("GUIDE.md", true));
    assert!(!rt.state.preview.active, "and in source once switched back");
}

const INLINE_IMAGES_MD: &str = "# ![Logo](assets/logo.png) Inline images\n\n| Kind | Picture |\n|:-----|--------:|\n| Badge | ![New](assets/new.png) |\n\n[![Logo](assets/logo.png)](https://a.example) [![New](assets/new.png)](https://b.example)\n";

#[test]
fn markdown_draws_images_in_a_table_cell_a_heading_and_a_row_of_badges() {
    use rune::render::KIND_IMAGE;

    let fx = create_preview_fixture();
    std::fs::write(fx.config.repo_path.join("INLINE.md"), INLINE_IMAGES_MD).unwrap();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file("INLINE.md", true);
    state.toggle_preview();
    assert!(state.preview.active);

    // Two distinct repository images: the heading and a badge share one, the cell and the
    // other badge share the other.
    assert_eq!(state.preview.markdown_image_count(), 2);
    assert_eq!(state.preview.markdown_inline_image_count(), 2);
    let body = state.preview.markdown_body().unwrap_or_default();
    assert!(body.contains("# :glintdiffimg0: Inline images"), "{body}");
    assert!(body.contains("| Badge | :glintdiffimg1: |"), "{body}");
    assert!(
        body.contains("[:glintdiffimg0:](https://a.example)"),
        "{body}"
    );
    assert!(
        body.contains("[:glintdiffimg1:](https://b.example)"),
        "{body}"
    );
    assert!(
        !body.contains("![Logo]") && !body.contains("![New]"),
        "{body}"
    );

    let mut rt = runtime(state, true);
    rt.state.preview.wait_for_images();
    rt.frame(2.0 / 60.0);

    // Heading, cell and both badges draw a picture on their line.
    let pictures = rt
        .instances
        .iter()
        .filter(|i| i.params[1] == KIND_IMAGE)
        .count();
    assert!(
        pictures >= 4,
        "expected four inline pictures, got {pictures}"
    );
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("Inline images"), "{drawn}");
    assert!(drawn.contains("Badge"), "{drawn}");
    assert!(
        !drawn.contains("![Logo]") && !drawn.contains("![New]"),
        "{drawn}"
    );
}

#[test]
fn a_markdown_link_opens_a_repository_file_and_nothing_outside_it() {
    let fx = create_preview_fixture();
    let repo = fx.config.repo_path.clone();
    // A picture outside the repository, and ways a hostile document might try to reach it.
    let outside = repo.parent().unwrap().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret.png"), png_bytes(8, 8, [1, 2, 3, 255])).unwrap();
    std::fs::write(repo.parent().unwrap().join("secret.md"), "# Secret\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, repo.join("linked")).unwrap();
    std::fs::write(
        repo.join("HOSTILE.md"),
        "![a](../outside/secret.png)\n\n![b](%2e%2e/outside/secret.png)\n\n\
         ![c](..%2foutside%2fsecret.png)\n\n![d](linked/secret.png)\n\n\
         ![e](file:///etc/hosts)\n\n![f](https://example.com/x.png)\n\n![ok](assets/new.png)\n",
    )
    .unwrap();

    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file("HOSTILE.md", true);
    state.toggle_preview();
    assert!(state.preview.active);
    // Only the image that is a file of the repository was read.
    assert_eq!(state.preview.markdown_image_count(), 1);
    let mut rt = runtime(state, true);

    for link in [
        "../secret.md",
        "%2e%2e/secret.md",
        "..%2fsecret.md",
        "%2e%2e%2fsecret.md",
        "linked/secret.png",
        "file:///etc/passwd",
        "/etc/passwd",
        "missing.md",
    ] {
        rt.update(|s, tx| s.open_preview_link(link, tx));
        assert_eq!(
            rt.state.selected_path.as_deref(),
            Some("HOSTILE.md"),
            "{link} must not open anything"
        );
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some(format!("Not opening {link}: not a file of this repository").as_str())
        );
    }

    // A file of the repository opens in the Source view, with or without a fragment.
    rt.update(|s, tx| s.open_preview_link("NOTES.md#top", tx));
    assert_eq!(rt.state.selected_path.as_deref(), Some("NOTES.md"));
}

const FRONT_MATTER_SKILL_MD: &str = "---\nname: verify\ndescription: Use when changes need checking before a commit, a push, or marking a pull request ready for review.\ntags: [checks, ci]\nhome: https://example.com/verify\nowner:\n  name: Jane\nmenu:\n  main:\n    weight: 1\n---\n\n# Verify\n\nRuns the checks.\n\n![Logo](assets/logo.png)\n";

/// The rectangle of the first text element that shows exactly `shown`.
fn rect_of_text(rt: &Runtime<AppState>, shown: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.text.as_deref() == Some(shown))
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("no text {shown:?}"))
}

#[test]
fn markdown_front_matter_is_a_card_of_properties_above_the_preview() {
    use crate::front_matter_ui::{CAPTION_KEY, CARD_KEY};

    let fx = create_preview_fixture();
    let repo = fx.config.repo_path.clone();
    std::fs::write(repo.join("SKILL.md"), FRONT_MATTER_SKILL_MD).unwrap();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file("SKILL.md", true);
    let mut rt = runtime(state, true);

    // Source: the file as it is written, and no card.
    assert!(drawn_text(&rt).contains("description: Use when changes"));
    assert!(rt.find(CARD_KEY).is_none());
    assert!(rt.state.preview.front_matter().is_none());

    press_key(&mut rt, "M");
    assert!(rt.state.preview.active);
    rt.state.preview.wait_for_images();
    rt.frame(2.0 / 60.0);
    assert!(rt.find(CARD_KEY).is_some());
    assert!(
        rt.find(CAPTION_KEY).is_none(),
        "read into rows, not shown raw"
    );

    // One row per key: the key, and its value to the right of it on the same line.
    for (row, key, value) in [
        (0, "name", "verify"),
        (
            1,
            "description",
            "Use when changes need checking before a commit, a push, or marking a pull request \
             ready for review.",
        ),
        (2, "tags", "checks, ci"),
        (3, "home", "https://example.com/verify"),
    ] {
        let pair = rect_of_key(&rt, &format!("front-matter-{row}"));
        let (key, value) = (rect_of_text(&rt, key), rect_of_text(&rt, value));
        assert!(key[0] < value[0], "{key:?} {value:?}");
        assert_eq!(key[1], value[1], "{key:?} {value:?}");
        assert!(
            value[1] >= pair[1] && value[1] + value[3] <= pair[1] + pair[3] + 0.5,
            "{value:?} in {pair:?}"
        );
    }
    // Nested once: indented rows. Nested deeper: as it is written.
    let (owner, nested) = (rect_of_text(&rt, "owner"), rect_of_text(&rt, "Jane"));
    assert!(nested[1] > owner[1]);
    assert!(rect_of_key(&rt, "front-matter-4-0")[1] > rect_of_key(&rt, "front-matter-4")[1]);
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("main:\n  weight: 1"), "{drawn}");

    // The document follows the card: no rule from the opening line, no heading made of the
    // keys, and its image is still read from the repository.
    assert!(!drawn.contains("name: verify"), "{drawn}");
    assert!(!drawn.contains("---"), "{drawn}");
    let card = rect_of_key(&rt, CARD_KEY);
    let heading = rect_of_text(&rt, "Verify");
    assert!(card[1] + card[3] <= heading[1], "{card:?} {heading:?}");
    assert!(drawn.contains("Runs the checks."), "{drawn}");
    assert_eq!(rt.state.preview.markdown_image_count(), 1);

    // A web address in a value opens in the browser; nothing else in the card is a link.
    assert_eq!(
        click_for_urls(&mut rt, "https://example.com/verify"),
        ["https://example.com/verify"]
    );

    // Back in the source nothing of the card is left.
    press_key(&mut rt, "M");
    assert!(rt.find(CARD_KEY).is_none());
    assert!(drawn_text(&rt).contains("name: verify"));
}

#[test]
fn front_matter_that_is_not_read_is_shown_as_written_and_a_rule_stays_a_rule() {
    use crate::front_matter_ui::{CAPTION_KEY, CARD_KEY};

    let fx = create_preview_fixture();
    let repo = fx.config.repo_path.clone();
    std::fs::write(
        repo.join("LIST.md"),
        "---\n- name: first\n- name: second # a comment\n---\n\n# List\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("POST.md"),
        "+++\ntitle = \"Release notes\"\ntags = [\"a\", \"b\"]\n\n[params]\nauthor = \"Jane\"\n+++\n\n# Post\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("DEEP.md"),
        "+++\n[menu.main]\nweight = 1\n+++\n\n# Deep\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("ENTRIES.md"),
        "+++\ntags = [\"a, b\", \"c\"]\n[[step]]\n[[step]]\nname = \"second\"\n+++\n\n# Entries\n",
    )
    .unwrap();
    std::fs::write(repo.join("RULE.md"), "---\n\n# Rule\n\n---\n\nBody\n").unwrap();
    std::fs::write(repo.join("OPEN.md"), "---\nname: never closed\n\n# Open\n").unwrap();

    let mut state = AppState::from_config(fx.config.clone(), false);
    state.preview.modes.markdown = glintdiff_core::preview::PreviewMode::Preview;
    state.open_repo_file("LIST.md", true);
    let mut rt = runtime(state, true);
    let open = |rt: &mut Runtime<AppState>, path: &str| {
        rt.update(|s, _| s.open_repo_file(path, true));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.preview.active, "{path}");
        drawn_text(rt)
    };

    // YAML whose top level is not keys: the block as written, under its format. Nothing of
    // it is lost and none of it is rendered as Markdown.
    let drawn = drawn_text(&rt);
    assert_eq!(text_of_key(&rt, CAPTION_KEY), "Front matter · YAML");
    assert!(drawn.contains("- name: first"), "{drawn}");
    assert!(drawn.contains("# a comment"), "{drawn}");
    assert!(drawn.contains("List"), "{drawn}");
    let caption = rect_of_key(&rt, CAPTION_KEY);
    assert!(caption[1] < rect_of_text(&rt, "List")[1]);

    // TOML between `+++` lines gets the same rows, in the order written.
    let drawn = open(&mut rt, "POST.md");
    assert!(rt.find(CARD_KEY).is_some() && rt.find(CAPTION_KEY).is_none());
    assert_eq!(
        rect_of_text(&rt, "title")[1],
        rect_of_text(&rt, "Release notes")[1]
    );
    assert_eq!(rect_of_text(&rt, "tags")[1], rect_of_text(&rt, "a, b")[1]);
    assert!(rect_of_text(&rt, "title")[1] < rect_of_text(&rt, "tags")[1]);
    assert!(rect_of_text(&rt, "params")[1] < rect_of_text(&rt, "Jane")[1]);
    assert!(!drawn.contains("+++"), "{drawn}");

    // An entry of a list of tables without keys still has its row, and a list entry that
    // holds a comma is quoted so the line cannot be read as more entries than there are.
    open(&mut rt, "ENTRIES.md");
    assert_eq!(
        rect_of_text(&rt, "tags")[1],
        rect_of_text(&rt, "\"a, b\", c")[1]
    );
    let (empty, second) = (
        rect_of_key(&rt, "front-matter-1-0"),
        rect_of_key(&rt, "front-matter-1-1-0"),
    );
    assert!(
        empty[3] > 0.0 && empty[1] < second[1],
        "{empty:?} {second:?}"
    );

    // TOML nested deeper than one level: as written.
    let drawn = open(&mut rt, "DEEP.md");
    assert_eq!(text_of_key(&rt, CAPTION_KEY), "Front matter · TOML");
    assert!(drawn.contains("[menu.main]"), "{drawn}");

    // A file that starts with a horizontal rule, and one whose block is never closed, have
    // no front matter: they render as they always did.
    for path in ["RULE.md", "OPEN.md"] {
        let drawn = open(&mut rt, path);
        assert!(rt.find(CARD_KEY).is_none(), "{path}");
        assert!(rt.state.preview.front_matter().is_none(), "{path}");
        assert!(drawn.contains(if path == "RULE.md" { "Body" } else { "Open" }));
    }
    let drawn = open(&mut rt, "OPEN.md");
    assert!(drawn.contains("name: never closed"), "{drawn}");
}

/// The callouts a frame draws, in reading order: the kind each one is labelled with, and
/// where it is drawn.
fn drawn_callouts(rt: &Runtime<AppState>) -> Vec<(String, [f32; 4])> {
    let mut alerts: Vec<(usize, String, [f32; 4])> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.role == "note")
        .filter_map(|e| {
            let index = e.key.as_deref()?.strip_prefix("md-alert-")?.parse().ok()?;
            Some((index, e.label?, e.rect))
        })
        .collect();
    alerts.sort_by_key(|(index, ..)| *index);
    alerts
        .into_iter()
        .map(|(_, label, rect)| (label, rect))
        .collect()
}

/// The kinds of the callouts a frame draws, in reading order.
fn drawn_alerts(rt: &Runtime<AppState>) -> Vec<String> {
    drawn_callouts(rt)
        .into_iter()
        .map(|(label, _)| label)
        .collect()
}

/// The colour of the first text element that shows exactly `shown`.
fn color_of_text(rt: &Runtime<AppState>, shown: &str) -> rune::Color {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.text.as_deref() == Some(shown))
        .and_then(|e| e.text_color)
        .unwrap_or_else(|| panic!("no text {shown:?}"))
}

#[test]
fn alerts_in_a_markdown_file_are_callouts_in_the_preview() {
    use glintdiff_core::markdown::{AlertKind, SAMPLE_ALERTS};

    let fx = create_preview_fixture();
    let repo = fx.config.repo_path.clone();
    std::fs::write(repo.join("ALERTS.md"), SAMPLE_ALERTS).unwrap();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file("ALERTS.md", true);
    let mut rt = runtime(state, true);

    // Source: the file as it is written.
    assert!(drawn_alerts(&rt).is_empty());

    press_key(&mut rt, "M");
    assert!(rt.state.preview.active);
    rt.frame(2.0 / 60.0);

    // One callout per kind, titled with the kind and without the line that names it.
    let titles: Vec<&str> = AlertKind::ALL.iter().map(|kind| kind.title()).collect();
    assert_eq!(drawn_alerts(&rt), titles);
    let drawn = drawn_text(&rt);
    for marker in ["[!TIP]", "[!IMPORTANT]", "[!WARNING]", "[!CAUTION]"] {
        assert!(!drawn.contains(marker), "{marker} in\n{drawn}");
    }
    // What the callouts hold is Markdown like the rest: a list, code, a link.
    for expected in [
        "Useful information a reader should know, even when skimming.",
        "the second thing",
        "git push --force",
    ] {
        assert!(drawn.contains(expected), "missing {expected:?} in\n{drawn}");
    }
    assert!(rt.find("https://example.com/tips").is_some());

    // Each kind has its colour, on the title and on the bar beside it, and the title says
    // the kind in a word.
    let theme = crate::GuiTheme::from_core(&rt.state.resolved_theme(true));
    let callouts = drawn_callouts(&rt);
    for (index, kind) in AlertKind::ALL.into_iter().enumerate() {
        let color = theme.alert_color(kind);
        assert_eq!(color_of_text(&rt, kind.title()), color, "{kind:?}");
        let callout = callouts[index].1;
        let bar = rt
            .elements()
            .into_iter()
            .find(|e| {
                !e.exiting
                    && e.fill == color
                    && e.rect[0] == callout[0]
                    && e.rect[1] == callout[1]
                    && e.rect[3] == callout[3]
            })
            .unwrap_or_else(|| panic!("no bar beside the {kind:?} callout"));
        assert!(bar.rect[2] <= 4.0, "{:?}", bar.rect);
    }

    // What is not an alert is the quote it always was, with its first line as text: another
    // kind, and a quote that is not at the top level of the document.
    assert_eq!(drawn.matches("[!NOTE]").count(), 1, "{drawn}");
    assert!(drawn.contains("[!DANGER]"), "{drawn}");
    assert!(drawn.contains("An ordinary quote stays an ordinary quote."));
    let quotes = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.role == "blockquote")
        .count();
    assert_eq!(quotes, 3);
}

/// The front matter card and the callouts are both drawn from what was read when the preview
/// loaded: a file with both shows both, and a file without alerts is drawn by one component,
/// as it was before there were callouts.
#[test]
fn a_file_with_front_matter_and_alerts_shows_the_card_and_the_callouts() {
    use crate::front_matter_ui::CARD_KEY;

    let fx = create_preview_fixture();
    let repo = fx.config.repo_path.clone();
    std::fs::write(
        repo.join("BOTH.md"),
        "---\nname: both\n---\n\n# Both\n\n> [!WARNING]\n> See [the guide][guide] first.\n\nAfter the [guide].\n\n[guide]: GUIDE.md\n",
    )
    .unwrap();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file("BOTH.md", true);
    let mut rt = runtime(state, true);
    press_key(&mut rt, "M");
    rt.frame(2.0 / 60.0);

    assert!(rt.find(CARD_KEY).is_some());
    assert_eq!(drawn_alerts(&rt), ["Warning"]);
    let drawn = drawn_text(&rt);
    assert!(!drawn.contains("[!WARNING]"), "{drawn}");
    assert!(!drawn.contains("name: both\n---"), "{drawn}");
    // A link defined at the end of the file resolves inside the callout and after it, and
    // the definition itself is drawn nowhere.
    assert!(!drawn.contains("[guide]"), "{drawn}");
    assert!(drawn.contains("See the guide first."), "{drawn}");
    assert!(drawn.contains("After the guide."), "{drawn}");

    // A link in a callout is a link of the file: it opens a file of the repository only.
    rt.update(|s, tx| s.open_preview_link("GUIDE.md", tx));
    assert_eq!(rt.state.selected_path.as_deref(), Some("GUIDE.md"));

    // No alert, no pieces: the document is one component.
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file("NOTES.md", true);
    let mut rt = runtime(state, true);
    press_key(&mut rt, "M");
    rt.frame(2.0 / 60.0);
    assert!(drawn_alerts(&rt).is_empty());
    assert!(!rt.elements().iter().any(|e| {
        e.key
            .as_deref()
            .is_some_and(|key| key.starts_with("md-piece-"))
    }));
}

/// An emoji shortcode is shown as its emoji in a file and in a description alike, in and
/// out of a callout, and never in code.
#[test]
fn emoji_shortcodes_are_emoji_in_a_file_and_in_a_description() {
    const TEXT: &str =
        "Shipped :rocket: at 10:30:45, `:rocket:` is code.\n\n> [!TIP]\n> :bulb: An idea.\n";

    let fx = create_preview_fixture();
    let repo = fx.config.repo_path.clone();
    std::fs::write(repo.join("EMOJI.md"), TEXT).unwrap();
    std::fs::write(repo.join("PLAIN.md"), "Done :tada:\n").unwrap();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file("EMOJI.md", true);
    let mut rt = runtime(state, true);
    press_key(&mut rt, "M");
    rt.frame(2.0 / 60.0);
    let in_file = drawn_text(&rt);
    for expected in ["Shipped 🚀 at ", "10:30:45", ":rocket:", "💡 An idea."] {
        assert!(
            in_file.contains(expected),
            "missing {expected:?} in\n{in_file}"
        );
    }
    assert_eq!(drawn_alerts(&rt), ["Tip"]);

    // Without an alert the document is still one component, drawn with its emoji.
    rt.update(|s, _| s.open_repo_file("PLAIN.md", true));
    rt.frame(1.0 / 60.0);
    if !rt.state.preview.active {
        press_key(&mut rt, "M");
    }
    rt.frame(2.0 / 60.0);
    assert!(drawn_text(&rt).contains("Done 🎉"), "{}", drawn_text(&rt));

    let fx = create_issue_fixture();
    let rt = pr_tab_with_description(&fx, TEXT);
    let in_description = drawn_text(&rt);
    for expected in ["🚀", "10:30:45", ":rocket:", "💡 An idea."] {
        assert!(
            in_description.contains(expected),
            "missing {expected:?} in\n{in_description}"
        );
    }
    assert_eq!(drawn_alerts(&rt), ["Tip"]);
    // What is exported and handed to tools is the description as it was written.
    let body = &rt.state.external.pull_request.as_ref().unwrap().body;
    assert_eq!(body, TEXT);
}

/// A callout is told by more than its colour, in every built-in theme: the five colours
/// differ from each other, and each is the one the core names for the kind.
#[test]
fn every_builtin_theme_has_a_colour_for_each_kind_of_alert() {
    use crate::GuiTheme;
    use glintdiff_core::markdown::AlertKind;
    use glintdiff_core::theme::{BUILTIN_THEME_IDS, Theme};

    for id in BUILTIN_THEME_IDS {
        let core = Theme::builtin(id).expect("a built-in theme");
        let theme = GuiTheme::from_core(&core);
        let colors = AlertKind::ALL.map(|kind| theme.alert_color(kind));
        for (index, kind) in AlertKind::ALL.into_iter().enumerate() {
            assert_eq!(
                colors[index],
                crate::theme::from_rgb(core.alert_color(kind)),
                "{id}, {kind:?}"
            );
            assert!(
                !colors[..index].contains(&colors[index]),
                "{id}: {kind:?} looks like another kind"
            );
        }
    }
}

#[test]
fn a_changed_markdown_file_previews_only_with_the_whole_file_in_the_desktop_app() {
    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.preview.modes.markdown = glintdiff_core::preview::PreviewMode::Preview;
    state.select_file("GUIDE.md");
    assert!(!state.preview.active, "a diff opens as text");
    let mut rt = runtime(state, true);
    assert!(rt.find("btn-toggle-preview").is_some());

    // A hunk-only diff stays text and says how to get a preview.
    press_key(&mut rt, "M");
    assert!(!rt.state.preview.active);
    let hint = rt.state.status_message.clone().unwrap();
    assert!(hint.contains("needs the whole file"), "{hint}");

    // With Full File on, the new side renders; reloading the file keeps the preview.
    rt.update(|s, _| s.toggle_full_context());
    press_key(&mut rt, "M");
    assert!(rt.state.preview.active);
    assert!(rt.find("preview-markdown").is_some());
    assert!(drawn_text(&rt).contains("Review guide"));
    rt.update(|s, _| s.toggle_whitespace());
    assert!(rt.state.preview.active);

    // Folding the context away again ends it.
    rt.update(|s, _| s.toggle_full_context());
    rt.frame(4.0 / 60.0);
    assert!(!rt.state.preview.active);
    assert!(rt.find("diff-scroll").is_some());

    // SVG is text too: its diff stays text until the whole file is shown, even when SVG
    // is set to open as a preview.
    rt.update(|s, _| {
        s.preview.modes.svg = glintdiff_core::preview::PreviewMode::Preview;
        s.select_file("assets/icon.svg");
    });
    assert!(!rt.state.preview.active);
    press_key(&mut rt, "M");
    assert!(!rt.state.preview.active);
    assert!(
        rt.state
            .status_message
            .as_deref()
            .unwrap()
            .contains("needs the whole file")
    );
    rt.update(|s, _| {
        s.toggle_full_context();
        s.toggle_preview();
        s.preview.wait_for_images();
    });
    rt.frame(5.0 / 60.0);
    rt.frame(6.0 / 60.0);
    assert!(rt.state.preview.active);
    assert!(rt.find("preview-image-new").is_some());
}

#[test]
fn a_changed_image_shows_old_and_new_side_by_side_and_zooms() {
    use crate::preview::ZoomStep;

    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file("assets/logo.png");
    assert!(state.preview.active, "images open as a preview");
    state.preview.wait_for_images();
    let mut rt = runtime(state, true);
    // A second frame draws with the stage sizes the first one measured.
    rt.frame(1.0 / 60.0);
    rt.frame(2.0 / 60.0);

    assert_eq!(
        text_of_key(&rt, "preview-image-facts"),
        format!(
            "Change: 4×2 → 2000×1500 · {} → {} ({})",
            glintdiff_core::preview::format_byte_size(
                png_bytes(4, 2, [255, 0, 0, 255]).len() as u64
            ),
            glintdiff_core::preview::format_byte_size(
                png_bytes(2000, 1500, [0, 0, 255, 128]).len() as u64
            ),
            glintdiff_core::preview::format_byte_delta(
                png_bytes(4, 2, [255, 0, 0, 255]).len() as u64,
                png_bytes(2000, 1500, [0, 0, 255, 128]).len() as u64
            ),
        )
    );
    assert!(text_of_key(&rt, "preview-caption-old").starts_with("Old · PNG image · 4×2 · "));
    assert!(text_of_key(&rt, "preview-caption-new").starts_with("New · PNG image · 2000×1500 · "));
    for key in [
        "preview-side-old",
        "preview-side-new",
        "preview-image-old",
        "preview-image-new",
        "btn-zoom-in",
        "btn-zoom-out",
        "btn-zoom-fit",
        "btn-zoom-actual",
    ] {
        assert!(rt.find(key).is_some(), "missing {key}");
    }
    let [old_size, new_size] = rt.state.preview.stage_sizes;
    assert!(
        old_size[0] > 100.0 && new_size[0] > 100.0,
        "{old_size:?} {new_size:?}"
    );
    assert!(
        (old_size[0] - new_size[0]).abs() < 2.0,
        "the two sides share the pane evenly"
    );

    // The image is larger than the pane, so it opens fitted; 100% and the keys zoom it.
    assert!(!rt.state.preview.new_zoom.zoomed());
    rt.update(|s, tx| s.zoom_preview(ZoomStep::ActualSize, tx));
    assert!(
        rt.state.preview.new_zoom.zoomed(),
        "actual size is above the fit"
    );
    assert!(
        !rt.state.preview.old_zoom.zoomed(),
        "the small image is already at 100%"
    );
    rt.update(|s, tx| s.zoom_preview(ZoomStep::Fit, tx));
    assert!(!rt.state.preview.new_zoom.zoomed());
    press_key(&mut rt, "+");
    assert!(rt.state.preview.new_zoom.zoomed());
    press_key(&mut rt, "0");
    assert!(!rt.state.preview.new_zoom.zoomed());
    press_key(&mut rt, "1");
    assert!(rt.state.preview.new_zoom.zoomed());

    // `M` falls back to the placeholder, which still says what changed.
    press_key(&mut rt, "M");
    assert!(!rt.state.preview.active);
    let placeholder = drawn_text(&rt);
    assert!(placeholder.contains("Binary file ("), "{placeholder}");
    assert!(
        placeholder.contains("Old: PNG image · 4×2 · "),
        "{placeholder}"
    );
    assert!(
        placeholder.contains("Change: 4×2 → 2000×1500 · "),
        "{placeholder}"
    );
    // Zoom keys are the image preview's only while it shows.
    press_key(&mut rt, "1");
    assert!(!rt.state.preview.active);

    // An added image has one side.
    rt.update(|s, _| {
        s.preview.modes.image = glintdiff_core::preview::PreviewMode::Preview;
        s.select_file("assets/new.png");
        s.preview.wait_for_images();
    });
    rt.frame(5.0 / 60.0);
    assert!(text_of_key(&rt, "preview-caption-new").starts_with("Added · PNG image · 16×16 · "));
    assert!(rt.find("preview-side-old").is_none());
}

#[test]
fn an_image_in_the_source_view_and_an_svg_preview() {
    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file("assets/new.png", true);
    assert!(state.preview.active);
    state.preview.wait_for_images();
    let mut rt = runtime(state, false);
    rt.frame(1.0 / 60.0);
    assert!(text_of_key(&rt, "preview-image-facts").starts_with("PNG image · 16×16 · "));
    assert!(rt.find("preview-image-new").is_some());

    // SVG is text first: it opens as source and previews on request.
    rt.update(|s, _| s.open_repo_file("assets/icon.svg", true));
    rt.frame(2.0 / 60.0);
    assert!(!rt.state.preview.active);
    assert!(drawn_text(&rt).contains("<svg"));
    rt.update(|s, _| {
        s.toggle_preview();
        s.preview.wait_for_images();
    });
    rt.frame(3.0 / 60.0);
    rt.frame(4.0 / 60.0);
    assert!(rt.state.preview.active);
    assert!(rt.find("preview-image-new").is_some());
    let picture = rt.state.preview.new.as_ref().unwrap();
    assert!(
        picture.image.error().is_none(),
        "{:?}",
        picture.image.error()
    );
    assert_eq!(picture.natural_size(), Some([24.0, 12.0]));
}

#[test]
fn an_undecodable_image_keeps_the_placeholder_with_a_reason() {
    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file("assets/broken.png");
    assert!(!state.preview.active);
    let mut rt = runtime(state, true);

    let screen = drawn_text(&rt);
    assert!(screen.contains("Binary file ("), "{screen}");
    assert!(screen.contains("Added: PNG image · "), "{screen}");
    assert!(
        screen.contains("No preview: not a readable PNG image"),
        "{screen}"
    );
    assert!(rt.find("preview-body").is_none());

    // The toggle says why instead of doing nothing.
    press_key(&mut rt, "M");
    assert!(!rt.state.preview.active);
    assert!(
        rt.state
            .status_message
            .as_deref()
            .unwrap()
            .starts_with("Preview unavailable: not a readable PNG image"),
        "{:?}",
        rt.state.status_message
    );
}

/// A PNG of the given pixel size padded past `len` bytes with data the decoder never reads.
fn padded_png(width: u32, height: u32, len: usize) -> Vec<u8> {
    let mut bytes = png_bytes(width, height, [0, 128, 255, 255]);
    bytes.resize(len, 0);
    bytes
}

#[test]
fn an_image_over_the_load_limit_previews_without_loading_it_by_hand() {
    const MIB: usize = 1024 * 1024;
    let fx = create_preview_fixture();
    let repo = fx.config.repo_path.clone();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} failed");
    };
    // Both sides over the 2 MiB load limit and under the 16 MiB image preview cap.
    git(&["checkout", "-q", "main"]);
    std::fs::write(repo.join("assets/big.png"), padded_png(4, 2, 3 * MIB)).unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "big image"]);
    git(&["checkout", "-q", "feat/safe-discount"]);
    git(&["merge", "-q", "main", "-m", "merge main"]);
    std::fs::write(repo.join("assets/big.png"), padded_png(8, 4, 3 * MIB)).unwrap();
    std::fs::write(repo.join("assets/huge.png"), padded_png(8, 4, 17 * MIB)).unwrap();
    std::fs::write(repo.join("BIG.md"), "# Big\n\n![big](assets/big.png)\n").unwrap();
    std::fs::write(repo.join("big.txt"), "a".repeat(3 * MIB)).unwrap();

    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file("assets/big.png");
    assert!(state.preview.active, "the image opens as a preview");
    state.preview.wait_for_images();
    let mut rt = runtime(state, true);
    rt.frame(1.0 / 60.0);
    rt.frame(2.0 / 60.0);
    assert!(rt.find("btn-load-anyway").is_none());
    assert!(rt.find("preview-image-old").is_some());
    assert!(rt.find("preview-image-new").is_some());
    assert!(text_of_key(&rt, "preview-caption-old").starts_with("Old · PNG image · 4×2 · 3.0 MiB"));
    assert!(text_of_key(&rt, "preview-caption-new").starts_with("New · PNG image · 8×4 · 3.0 MiB"));
    for side in [&rt.state.preview.old, &rt.state.preview.new] {
        let picture = side.as_ref().unwrap();
        assert!(
            picture.image.error().is_none(),
            "{:?}",
            picture.image.error()
        );
    }

    // Over the image preview cap: a binary file whose preview says so as an image.
    rt.update(|s, _| s.select_file("assets/huge.png"));
    rt.frame(3.0 / 60.0);
    let screen = drawn_text(&rt);
    assert!(screen.contains("Binary file ("), "{screen}");
    assert!(
        screen.contains("image is 17.0 MiB; previews are limited to 16.0 MiB"),
        "{screen}"
    );
    assert!(!screen.contains("Large file"), "{screen}");
    assert!(rt.find("btn-load-anyway").is_none());

    // Text over the load limit keeps its notice and "Load anyway".
    rt.update(|s, _| s.select_file("big.txt"));
    rt.frame(4.0 / 60.0);
    assert!(drawn_text(&rt).contains("Large file not loaded (> 2 MiB: "));
    assert!(rt.find("btn-load-anyway").is_some());

    // An image over the load limit that a Markdown file links to is drawn too.
    rt.update(|s, _| {
        s.open_repo_file("BIG.md", true);
        s.toggle_preview();
        s.preview.wait_for_images();
    });
    rt.frame(5.0 / 60.0);
    assert!(rt.state.preview.active);
    assert_eq!(rt.state.preview.markdown_image_count(), 1);
}

#[test]
fn the_markdown_preview_shows_html_as_text_marks_remote_images_and_links_a_lone_image() {
    let fx = create_preview_fixture();
    let readme = "# Readme\n\n<picture><img src=\"assets/new.png\"></picture>\n\nInline <img src=\"assets/new.png\"> here.\n\n[![Logo](assets/new.png)](https://example.com/home)\n\n| Cell |\n| - |\n| ![cell](assets/logo.png) |\n\n![remote](https://example.com/a.png)\n\n![plain](assets/logo.png)\n";
    std::fs::write(fx.config.repo_path.join("README.md"), readme).unwrap();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file("README.md", true);
    state.toggle_preview();
    state.preview.wait_for_images();
    let mut rt = runtime(state, true);
    rt.frame(1.0 / 60.0);
    rt.frame(2.0 / 60.0);
    assert!(rt.state.preview.active);

    // HTML is the text it is written as; nothing was read for it.
    let shown = drawn_text(&rt)
        .chars()
        // The bidi isolates the Markdown component draws around runs of text.
        .filter(|c| !('\u{2066}'..='\u{2069}').contains(c))
        .collect::<String>();
    assert!(
        shown.contains("<picture><img src=\"assets/new.png\"></picture>"),
        "{shown}"
    );
    assert!(
        shown.contains("Inline <img src=\"assets/new.png\"> here."),
        "{shown}"
    );
    // The remote image is a placeholder, never a picture or a broken one.
    assert!(shown.contains("[image: remote]"), "{shown}");
    let elements = rt.elements();
    let live = || elements.iter().filter(|e| !e.exiting);
    assert!(
        !live().any(|e| e.role == "image" && e.label.as_deref() == Some("remote")),
        "a remote image is drawn as no image"
    );
    // The plain image is a picture; the one in the table cell is a picture on the cell's line,
    // written as a `:name:` and drawn through the image hook.
    assert_eq!(live().filter(|e| e.role == "image").count(), 1);
    assert_eq!(rt.state.preview.markdown_inline_image_count(), 1);
    let body = rt.state.preview.markdown_body().unwrap_or_default();
    assert!(body.contains("| :glintdiffimg0: |"), "{body}");
    assert!(!body.contains("![cell]"), "{body}");

    // The linked image alone in its paragraph is a picture that follows the link.
    let linked = live()
        .find(|e| e.role == "link" && e.label.as_deref() == Some("Logo"))
        .map(|e| e.rect)
        .expect("the linked image");
    let (x, y) = (linked[0] + linked[2] / 2.0, linked[1] + linked[3] / 2.0);
    let _ = rt.take_url_requests();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.take_url_requests(), ["https://example.com/home"]);
    // Only the two images of the repository were read, each once.
    assert_eq!(rt.state.preview.markdown_image_count(), 2);
}
#[test]
fn toggling_the_preview_carries_the_reading_position_over() {
    use crate::preview::{PREVIEW_SCROLL_KEY, SOURCE_SCROLL_KEY};

    let fx = create_preview_fixture();
    let mut long = String::new();
    for section in 1..=120 {
        long.push_str(&format!(
            "## Section {section}\n\nBody of section {section}.\n\n"
        ));
    }
    std::fs::write(fx.config.repo_path.join("LONG.md"), long).unwrap();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file("LONG.md", true);
    let mut rt = runtime(state, true);

    // Read halfway down the source, then switch to the preview.
    rt.update(|_, tx| tx.scroll_to_instant(SOURCE_SCROLL_KEY, 0.0, 100_000.0));
    rt.frame(1.0 / 60.0);
    rt.frame(2.0 / 60.0);
    press_key(&mut rt, "M");
    let (target, fraction) = rt
        .state
        .preview
        .pending_scroll()
        .expect("a scroll is pending");
    assert_eq!(target, PREVIEW_SCROLL_KEY);
    assert!(fraction > 0.99, "scrolled to the end: {fraction}");

    // Once the preview has been laid out it is scrolled to the same place.
    rt.frame(4.0 / 60.0);
    rt.update(|s, tx| {
        assert!(s.preview.apply_pending_scroll(tx));
    });
    rt.frame(5.0 / 60.0);
    assert_eq!(rt.state.preview.pending_scroll(), None);
    assert!(drawn_text(&rt).contains("Body of section 120."));

    // And back: the source opens at the end too.
    press_key(&mut rt, "M");
    let (target, fraction) = rt
        .state
        .preview
        .pending_scroll()
        .expect("a scroll is pending");
    assert_eq!(target, SOURCE_SCROLL_KEY);
    assert!(fraction > 0.99, "{fraction}");
}

#[test]
fn settings_list_how_each_previewable_kind_opens() {
    use glintdiff_core::preview::{PreviewClass, PreviewMode};
    use glintdiff_core::settings_changes::SettingId;

    let fx = create_preview_fixture();
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.settings.config_path_override = Some(dir.path().join("config.toml"));
    state.open_settings();
    state.settings.section = crate::settings::SettingsSection::Diff;
    let mut rt = runtime(state, true);
    for key in [
        "settings-preview-image",
        "settings-preview-svg",
        "settings-preview-markdown",
    ] {
        assert!(rt.find(key).is_some(), "missing {key}");
    }

    // Changing the draft marks the row unsaved; saving makes it how Markdown opens.
    rt.update(|s, _| {
        s.settings.draft.diff.preview.markdown = PreviewMode::Preview;
        s.apply_settings_live_preview(true);
    });
    assert_eq!(rt.state.preview.modes.markdown, PreviewMode::Source);
    assert!(
        !rt.state
            .settings
            .changes()
            .state(SettingId::Preview(PreviewClass::Markdown))
            .is_default()
    );
    rt.update(|s, _| {
        assert!(s.save_settings(true));
    });
    assert_eq!(rt.state.preview.modes.markdown, PreviewMode::Preview);
    assert_eq!(
        rt.state.app_config.diff.preview.markdown,
        PreviewMode::Preview
    );
    rt.update(|s, _| s.open_repo_file("NOTES.md", true));
    assert!(rt.state.preview.active, "Markdown now opens rendered");
}

fn review_queue_problem_config() -> glintdiff_core::config::AppConfig {
    let mut config = glintdiff_core::config::AppConfig::default();
    config.review_queue.refresh_after_minutes = 0;
    config.review_queue.views = vec![glintdiff_core::review_queue::QueueView {
        name: "Broken".to_string(),
        query: "milestone:done".to_string(),
    }];
    config
}

#[test]
fn a_review_queue_problem_does_not_block_settings_save() {
    let fx = create_fixture();
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("config.toml");
    let mut state = app_without_cli_theme(&fx, review_queue_problem_config());
    let status = state.status_message.clone().unwrap_or_default();
    assert!(
        status.ends_with("Edit [review_queue] in config.toml."),
        "{status}"
    );
    state.settings.config_path_override = Some(cfg_path.clone());
    state.open_settings();
    let mut rt = runtime(state, true);
    rt.frame(1.0 / 60.0);

    // The footer offers Save and names no blocking validation error.
    assert_eq!(text_of_key(&rt, "settings-save-label"), "Save");
    assert_eq!(
        text_of_key(&rt, "settings-footer-text"),
        cfg_path.display().to_string()
    );
    assert!(rt.find("settings-save-btn").is_some());

    rt.update(|s, _| assert!(s.save_settings(true)));
    assert!(cfg_path.exists(), "the settings file was not written");
    let status = rt.state.status_message.clone().unwrap_or_default();
    assert!(!status.starts_with("Cannot save"), "{status}");
    assert!(status.contains("Saved settings"), "{status}");
}

#[test]
fn a_non_queue_problem_still_blocks_settings_save() {
    let fx = create_fixture();
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("config.toml");
    let mut config = review_queue_problem_config();
    config.diff.context_lines = 99;
    let mut state = app_without_cli_theme(&fx, config);
    state.settings.config_path_override = Some(cfg_path.clone());
    state.open_settings();
    let mut rt = runtime(state, true);
    rt.frame(1.0 / 60.0);

    assert!(
        text_of_key(&rt, "settings-footer-text").starts_with("✗ diff.context_lines:"),
        "{}",
        text_of_key(&rt, "settings-footer-text")
    );
    rt.update(|s, _| assert!(!s.save_settings(true)));
    assert!(!cfg_path.exists());
    let status = rt.state.status_message.clone().unwrap_or_default();
    assert!(
        status.starts_with("Cannot save settings (diff.context_lines)"),
        "{status}"
    );
}

#[test]
fn a_review_queue_problem_is_reported_at_start() {
    let fx = create_fixture();
    let state = app_without_cli_theme(&fx, review_queue_problem_config());
    let status = state.status_message.clone().unwrap_or_default();
    assert!(
        status.ends_with("Edit [review_queue] in config.toml."),
        "{status}"
    );
}

#[test]
fn a_theme_warning_wins_the_start_line_over_a_review_queue_problem() {
    let fx = create_fixture();
    let mut config = review_queue_problem_config();
    config.ui.theme = "no-such-theme".to_string();
    let state = app_without_cli_theme(&fx, config);
    let status = state.status_message.clone().unwrap_or_default();
    assert!(status.contains("Unknown theme 'no-such-theme'"), "{status}");
    assert!(
        !status.ends_with("Edit [review_queue] in config.toml."),
        "{status}"
    );
}

#[test]
fn settings_panel_live_preview_save_cancel_and_reduced_motion() {
    use glintdiff_core::config::{AnimationMode, AppConfig};

    let fx = create_fixture();
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("glintdiff").join("config.toml");

    let mut state = AppState::from_config_with_app_config(
        fx.config.clone(),
        AppConfig::default(),
        glintdiff_core::theme::ThemeRegistry::builtin(),
        false,
    );
    state.settings.config_path_override = Some(cfg_path.clone());
    // Seed an in-progress comment draft to verify Settings never discards it.
    state.composer_body.text = "in-progress draft".to_string();

    let mut rt = runtime(state, true);
    assert!(rt.find("btn-settings").is_some());

    // 1. Open Settings via `⌘,`.
    let cmd_comma = KeyEvent {
        key: Key::Command(','),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    };
    rt.update(|s, tx| {
        handle_key(s, &cmd_comma, tx);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.settings.open);
    assert!(rt.find("settings-dialog").is_some());
    assert!(rt.find("settings-sidebar").is_some());
    assert!(rt.find("settings-search-input").is_some());

    // 1b. Cross-section search filters rows across all sections; Esc clears search before closing.
    rt.update(|s, _| {
        s.settings.search_query.text = "whitespace".to_string();
    });
    rt.frame(1.5 / 60.0);
    assert!(rt.find("settings-diff-ws").is_some());
    assert!(rt.find("settings-search-clear").is_some());
    let esc_clear = KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &esc_clear, tx);
    });
    rt.frame(1.8 / 60.0);
    assert!(rt.state.settings.open, "first Esc clears search query");
    assert!(rt.state.settings.search_query.text.is_empty());

    // 2. Live-preview theme change and Esc rollback preserves draft & reverts theme.
    let initial_theme = rt.state.theme_spec.clone();
    rt.update(|s, _| {
        s.settings.draft.ui.theme = "nord".to_string();
        s.apply_settings_live_preview(true);
    });
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.theme_spec, "nord");

    let esc = KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &esc, tx);
    });
    rt.frame(3.0 / 60.0);
    assert!(!rt.state.settings.open);
    assert_eq!(rt.state.theme_spec, initial_theme);
    assert_eq!(rt.state.composer_body.text, "in-progress draft");

    // 3. Re-open Settings, test Animations & Motion subsection under Appearance & UI + OS reduced motion wiring.
    rt.update(|s, _| {
        s.open_settings();
        s.settings.section = crate::settings::SettingsSection::Appearance;
    });
    rt.set_system_reduced_motion(true);
    rt.frame(4.0 / 60.0);
    assert!(rt.find("settings-subsection-theme-window").is_some());
    assert!(rt.find("settings-subsection-fonts").is_some());
    assert!(rt.find("settings-subsection-animations").is_some());
    assert!(rt.find("settings-nav-fonts").is_none());
    assert!(rt.find("settings-nav-animations").is_none());
    assert!(rt.find("settings-anim-panels").is_some());
    assert!(rt.state.effective_animations().is_reduced_motion(true));

    // Explicit `On` overrides OS reduced motion; `Off` forces reduced motion even when OS is false.
    rt.update(|s, _| {
        s.settings.draft.ui.animations.mode = AnimationMode::On;
        s.settings.draft.ui.animations.speed_scale = 0.5;
        s.apply_settings_live_preview(true);
    });
    rt.frame(5.0 / 60.0);
    assert!(!rt.state.effective_animations().is_reduced_motion(true));

    rt.set_system_reduced_motion(false);
    rt.update(|s, _| {
        s.settings.draft.ui.animations.mode = AnimationMode::Off;
        s.apply_settings_live_preview(true);
    });
    rt.frame(6.0 / 60.0);
    assert!(rt.state.effective_animations().is_reduced_motion(false));

    // 4. Providers section rejects raw tokens before saving, then persists atomically once fixed.
    rt.update(|s, _| {
        s.settings.section = crate::settings::SettingsSection::Providers;
        s.settings
            .provider_edits
            .entry((ProviderKind::GitHub, SetupField::Token))
            .or_default()
            .text = "ghp_raw_secret_token".to_string();
        s.settings.sync_draft_from_text_edits();
        s.revalidate_settings();
    });
    rt.frame(7.0 / 60.0);
    assert!(rt.find("settings-github-method").is_some());
    assert!(rt.find("settings-github-token").is_some());
    assert!(
        rt.find("settings-atlassian-base-url").is_none(),
        "Atlassian is off by default, so its fields stay hidden"
    );
    assert!(
        !rt.state.save_settings(true),
        "raw token must fail validation"
    );
    assert!(rt.state.settings.open);
    assert!(!cfg_path.exists());

    rt.update(|s, _| {
        s.settings
            .provider_edits
            .entry((ProviderKind::GitHub, SetupField::Token))
            .or_default()
            .text = "GITHUB_TOKEN".to_string();
        s.settings.draft.diff.context_lines = 5;
        // Atlassian: pick "MCP" (index 1); only the server field appears.
        s.settings.set_provider_method(ProviderKind::Atlassian, 1);
        s.revalidate_settings();
    });
    rt.frame(8.0 / 60.0);
    assert!(rt.find("settings-atlassian-mcp-server").is_some());
    assert!(rt.find("settings-atlassian-problem").is_some());
    assert!(rt.find("settings-atlassian-mcp-token").is_none());
    assert!(rt.find("settings-atlassian-base-url").is_none());
    assert!(rt.find("settings-atlassian-email").is_none());

    // A URL is a hosted server: the bearer token field appears.
    let set_server = |s: &mut AppState, value: &str| {
        s.settings
            .provider_edits
            .entry((ProviderKind::Atlassian, SetupField::McpServer))
            .or_default()
            .text = value.to_string();
        s.settings.sync_draft_from_text_edits();
        s.revalidate_settings();
    };
    rt.update(|s, _| set_server(s, "https://mcp.atlassian.com/v1/mcp"));
    rt.frame(9.0 / 60.0);
    assert!(rt.find("settings-atlassian-mcp-token").is_some());
    assert!(rt.find("settings-atlassian-problem").is_none());

    // A command is a local stdio server: no token field.
    rt.update(|s, _| set_server(s, "docker mcp gateway run --servers atlassian"));
    rt.frame(10.0 / 60.0);
    assert!(rt.find("settings-atlassian-mcp-token").is_none());
    assert!(rt.state.save_settings(true), "valid settings should save");
    assert!(!rt.state.settings.open);

    let reloaded = AppConfig::load_from(&cfg_path).expect("saved config loads cleanly");
    assert_eq!(reloaded.ui.animations.mode, AnimationMode::Off);
    assert_eq!(reloaded.diff.context_lines, 5);
    assert_eq!(reloaded.github.token_env.as_deref(), Some("GITHUB_TOKEN"));
    assert_eq!(
        reloaded.atlassian.backend,
        glintdiff_core::config::AtlassianBackend::Mcp
    );
    match reloaded.mcp_servers.get("atlassian") {
        Some(glintdiff_core::config::McpServerConfig::Stdio { command, args, .. }) => {
            assert_eq!(command, "docker");
            assert_eq!(args, &["mcp", "gateway", "run", "--servers", "atlassian"]);
        }
        other => panic!("expected docker gateway stdio entry, got {other:?}"),
    }
}

// ── Fonts (`[ui.fonts]`) ─────────────────────────────────────────────────────────────────────

fn font_app(fx: &Fixture, config: glintdiff_core::config::AppConfig) -> AppState {
    AppState::from_config_with_app_config(
        fx.config.clone(),
        config,
        glintdiff_core::theme::ThemeRegistry::builtin(),
        false,
    )
}

/// Typography of the first mounted text element showing exactly `shown`.
fn style_of_text(rt: &Runtime<AppState>, shown: &str) -> rune::ResolvedTextStyle {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.text.as_deref() == Some(shown))
        .and_then(|e| e.text_style)
        .unwrap_or_else(|| panic!("no text element showing {shown:?}"))
}

/// Typography of a diff line of the fixture's focused file, drawn in the code font.
fn code_style(rt: &Runtime<AppState>) -> rune::ResolvedTextStyle {
    style_of_text(rt, "pub fn discount(price: i64, pct: i64) -> i64 {")
}

/// What a keyed text element shows.
fn text_of_key(rt: &Runtime<AppState>, key: &str) -> String {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .and_then(|e| e.text)
        .unwrap_or_else(|| panic!("no text element keyed {key:?}"))
}

fn test_font_catalog() -> crate::settings::fonts::FontCatalog {
    use glintdiff_core::font_settings::FontFamilyEntry;
    let entries: Vec<FontFamilyEntry> = [("Georgia", false), ("Menlo", true), ("Monaco", true)]
        .into_iter()
        .map(|(name, monospace)| FontFamilyEntry {
            name: name.to_string(),
            monospace,
        })
        .collect();
    crate::settings::fonts::FontCatalog::Ready(entries.into())
}

#[test]
fn default_fonts_reproduce_the_built_in_text_styles() {
    use glintdiff_core::config::FontConfig;
    use glintdiff_core::font_settings::ResolvedFonts;
    use rune::TextStyle;
    use rune_kit::syntax::Syntax;

    use crate::syntax::syntax_theme;
    use crate::theme::GuiTheme;

    // The metrics the app was built with before fonts became configurable.
    let theme = GuiTheme::dark();
    let k = theme.kit();
    assert_eq!(
        theme.ui(&k),
        TextStyle {
            size: 12.5,
            line_height: 17.0,
            ..k.ty.ui
        }
    );
    assert_eq!(
        theme.ui_semibold(&k),
        TextStyle {
            size: 12.5,
            line_height: 17.0,
            weight: 600.0,
            ..k.ty.ui_medium
        }
    );
    assert_eq!(
        theme.small(&k),
        TextStyle {
            size: 11.5,
            line_height: 15.0,
            ..k.ty.text_small
        }
    );
    assert_eq!(
        theme.section_heading(&k),
        TextStyle {
            size: 10.5,
            line_height: 14.0,
            weight: 600.0,
            tracking: 0.7,
            ..k.ty.ui_medium
        }
    );
    assert_eq!(
        theme.mono(&k),
        TextStyle {
            size: 12.0,
            line_height: 17.0,
            ..k.ty.mono
        }
    );
    assert_eq!(
        theme.mono_small(&k),
        TextStyle {
            size: 11.0,
            line_height: 15.0,
            ..k.ty.mono
        }
    );
    assert_eq!(
        syntax_theme(&theme, &k).weight(Syntax::Heading),
        Some(650.0)
    );

    // A default `[ui.fonts]` leaves the widget type tokens exactly as the kit made them.
    let explicit = GuiTheme::dark().with_fonts(ResolvedFonts::from_config(&FontConfig::default()));
    let ek = explicit.kit();
    assert_eq!(ek.ty.ui, k.ty.ui);
    assert_eq!(ek.ty.text_small, k.ty.text_small);
    assert_eq!(ek.ty.mono, k.ty.mono);

    // Custom fonts flow into every helper and into the widget tokens.
    let mut fonts = FontConfig::default();
    fonts.code.size = 16.0;
    fonts.code.letter_spacing = 0.5;
    fonts.code.bold_weight = 800;
    fonts.interface.size = 15.0;
    fonts.interface.line_height = 1.6;
    fonts.interface.letter_spacing = 0.2;
    let custom = GuiTheme::dark().with_fonts(ResolvedFonts::from_config(&fonts));
    let ck = custom.kit();

    let mono = custom.mono(&ck);
    assert_eq!((mono.size, mono.line_height), (16.0, 23.0));
    assert_eq!(mono.tracking, k.ty.mono.tracking + 0.5);
    assert_eq!(mono.family, k.ty.mono.family);
    let mono_small = custom.mono_small(&ck);
    assert_eq!((mono_small.size, mono_small.line_height), (15.0, 21.0));

    let ui = custom.ui(&ck);
    assert_eq!((ui.size, ui.line_height), (15.0, 24.0));
    assert_eq!(ui.tracking, k.ty.ui.tracking + 0.2);
    let small = custom.small(&ck);
    assert_eq!((small.size, small.line_height), (14.0, 22.0));
    let heading = custom.section_heading(&ck);
    assert_eq!((heading.size, heading.line_height), (13.0, 20.0));
    assert!((heading.tracking - 0.9).abs() < 1e-6);
    assert_eq!(custom.ui_semibold(&ck).weight, 600.0);

    assert_eq!(ck.ty.ui.size, k.ty.ui.size * 15.0 / 12.5);
    assert_eq!(ck.ty.ui.tracking, k.ty.ui.tracking + 0.2);
    assert_eq!(ck.ty.mono.size, k.ty.mono.size * 16.0 / 12.0);
    assert_eq!(
        syntax_theme(&custom, &ck).weight(Syntax::Heading),
        Some(800.0)
    );
}

#[test]
fn fonts_settings_search_live_preview_cancel_and_save() {
    use glintdiff_core::config::{AppConfig, FontConfig};
    use glintdiff_core::font_settings::{FontField, FontRole};

    use crate::settings::SettingsSection;

    let fx = create_fixture();
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("glintdiff").join("config.toml");

    let mut state = font_app(&fx, AppConfig::default());
    state.settings.config_path_override = Some(cfg_path.clone());
    state.fonts_ui.catalog = test_font_catalog();
    state.composer_body.text = "in-progress draft".to_string();
    assert!(state.selected_path.is_some(), "a file is focused");

    let mut rt = runtime(state, true);
    rt.update(|s, tx| {
        s.poll_fonts(tx);
    });
    assert_eq!(rt.font_families(), ("Inter", "ui-monospace"));
    let built_in = code_style(&rt);
    assert_eq!((built_in.size, built_in.line_height), (12.0, 17.0));

    // 1. Appearance & UI lists Theme & Window, Fonts (every row, both previews, reset button),
    //    and Animations & Motion under an 8-section sidebar.
    assert_eq!(SettingsSection::ALL.len(), 8);
    rt.update(|s, _| {
        s.open_settings();
        s.settings.section = SettingsSection::Appearance;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-nav-fonts").is_none());
    assert!(rt.find("settings-nav-animations").is_none());
    for key in [
        "settings-nav-appearance",
        "settings-subsection-theme-window",
        "settings-subsection-fonts",
        "settings-subsection-animations",
        "settings-font-code-family",
        "settings-font-code-family-input",
        "settings-font-code-size",
        "settings-font-code-line-height",
        "settings-font-code-letter-spacing",
        "settings-font-code-bold-weight",
        "settings-font-code-preview",
        "settings-font-interface-family",
        "settings-font-interface-size",
        "settings-font-interface-line-height",
        "settings-font-interface-letter-spacing",
        "settings-font-interface-preview",
        "settings-font-reset",
        "settings-anim-mode",
        "settings-anim-speed",
        "settings-anim-panels",
        "settings-anim-modals",
        "settings-anim-scroll",
        "settings-anim-landing",
    ] {
        assert!(
            rt.find(key).is_some(),
            "Appearance & UI section is missing {key}"
        );
    }
    assert!(rt.find("settings-font-interface-bold-weight").is_none());
    assert_eq!(text_of_key(&rt, "settings-font-code-size-value"), "12 pt");
    assert_eq!(
        text_of_key(&rt, "settings-font-code-line-height-value"),
        "1.42 (17 px)"
    );
    // The preview is drawn in the code font, with its emphasised heading at the bold weight.
    assert_eq!(style_of_text(&rt, "## Review notes").size, 12.0);

    // 2. Settings search reaches theme, font, and animation rows from any section with accurate
    //    match counts on Appearance & UI, hiding unmatched subsections.
    rt.update(|s, _| {
        s.settings.section = SettingsSection::Diff;
        s.settings.search_query.text = "letter spacing".to_string();
    });
    rt.frame(2.0 / 60.0);
    assert!(rt.find("settings-font-code-letter-spacing").is_some());
    assert!(rt.find("settings-font-interface-letter-spacing").is_some());
    assert!(rt.find("settings-font-code-size").is_none());
    assert!(rt.find("settings-font-code-preview").is_none());
    assert!(rt.find("settings-subsection-fonts").is_some());
    assert!(rt.find("settings-subsection-theme-window").is_none());
    assert!(rt.find("settings-subsection-animations").is_none());
    assert_eq!(text_of_key(&rt, "settings-nav-appearance-badge"), "2");

    rt.update(|s, _| s.settings.search_query.text = "font".to_string());
    rt.frame(3.0 / 60.0);
    assert!(rt.find("settings-font-code-family").is_some());
    assert!(rt.find("settings-font-interface-size").is_some());
    assert_eq!(text_of_key(&rt, "settings-nav-appearance-badge"), "9");

    rt.update(|s, _| s.settings.search_query.text = "motion".to_string());
    rt.frame(3.5 / 60.0);
    assert!(rt.find("settings-anim-mode").is_some());
    assert!(rt.find("settings-anim-landing").is_some());
    assert!(rt.find("settings-subsection-animations").is_some());
    assert!(rt.find("settings-subsection-fonts").is_none());
    assert_eq!(text_of_key(&rt, "settings-nav-appearance-badge"), "6");

    // Searching "window" finds the Theme & Window workspace toggles under Appearance & UI.
    rt.update(|s, _| s.settings.search_query.text = "window".to_string());
    rt.frame(3.6 / 60.0);
    assert!(rt.find("settings-toggle-inspector").is_some());
    assert!(rt.find("settings-toggle-recent").is_some());
    assert!(rt.find("settings-subsection-theme-window").is_some());
    assert!(rt.find("settings-subsection-fonts").is_none());
    assert_eq!(text_of_key(&rt, "settings-nav-appearance-badge"), "2");

    // Queries that only match extra preview/reset keywords must not render an orphan Fonts
    // subsection header, preview-only cards, or a lone Reset button.
    for query in ["preview", "default"] {
        rt.update(|s, _| s.settings.search_query.text = query.to_string());
        rt.frame(3.7 / 60.0);
        assert!(
            rt.find("settings-subsection-fonts").is_none(),
            "orphan Fonts subsection rendered for query {query:?}"
        );
        assert!(
            rt.find("settings-font-code-preview").is_none(),
            "orphan code preview rendered for query {query:?}"
        );
        assert!(
            rt.find("settings-font-interface-preview").is_none(),
            "orphan interface preview rendered for query {query:?}"
        );
        assert!(
            rt.find("settings-font-reset").is_none(),
            "orphan font reset button rendered for query {query:?}"
        );
    }

    rt.update(|s, _| {
        s.settings.search_query.text.clear();
        s.settings.section = SettingsSection::Appearance;
    });

    // 3. Stepping the size restyles the whole app at once, without touching the saved config.
    rt.update(|s, _| s.step_font_setting(FontRole::Code, FontField::Size, 4, true));
    rt.frame(4.0 / 60.0);
    let previewed = code_style(&rt);
    assert_eq!((previewed.size, previewed.line_height), (14.0, 20.0));
    assert_eq!(text_of_key(&rt, "settings-font-code-size-value"), "14 pt");
    assert_eq!(style_of_text(&rt, "## Review notes").size, 14.0);
    assert_eq!(rt.state.app_config.ui.fonts, FontConfig::default());

    rt.update(|s, _| s.step_font_setting(FontRole::Interface, FontField::Size, 3, true));
    rt.frame(5.0 / 60.0);
    assert_eq!(style_of_text(&rt, "GlintDiff").size, 14.0);
    assert_eq!(
        text_of_key(&rt, "settings-font-interface-size-value"),
        "14 pt"
    );

    // 4. Typing a family switches Rune's font slot, falling back to the launch default.
    rt.update(|s, tx| {
        s.fonts_ui.code_family.text = "Menlo".to_string();
        s.font_family_typed(FontRole::Code, true);
        s.poll_fonts(tx);
    });
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.state.settings.draft.ui.fonts.code.family, "Menlo");
    assert_eq!(rt.font_families(), ("Inter", "\"Menlo\", ui-monospace"));
    assert!(rt.find("settings-font-code-family-hint").is_none());

    // A proportional or missing family is allowed, with a non-blocking hint.
    rt.update(|s, _| {
        s.fonts_ui.code_family.text = "Georgia".to_string();
        s.font_family_typed(FontRole::Code, true);
    });
    rt.frame(7.0 / 60.0);
    assert!(text_of_key(&rt, "settings-font-code-family-hint").contains("monospaced"));
    rt.update(|s, _| {
        s.fonts_ui.code_family.text = "Definitely Not Installed Mono".to_string();
        s.font_family_typed(FontRole::Code, true);
    });
    rt.frame(8.0 / 60.0);
    assert_eq!(
        text_of_key(&rt, "settings-font-code-family-hint"),
        "Font not installed, using default"
    );
    assert!(rt.state.settings.validation_errors.is_empty());

    // 5. The picker narrows to what is typed and applies a pick.
    rt.update(|s, _| {
        s.fonts_ui.code_family.text = "mon".to_string();
        s.font_family_typed(FontRole::Code, true);
        s.toggle_font_picker(FontRole::Code);
    });
    rt.frame(9.0 / 60.0);
    assert!(rt.find("settings-font-code-picker").is_some());
    assert!(rt.find("settings-font-code-choice-Monaco").is_some());
    assert!(rt.find("settings-font-code-choice-Menlo").is_none());
    rt.update(|s, tx| {
        s.choose_font_family(FontRole::Code, "Monaco", true);
        s.poll_fonts(tx);
    });
    rt.frame(10.0 / 60.0);
    assert_eq!(rt.state.fonts_ui.code_family.text, "Monaco");
    assert_eq!(rt.font_families(), ("Inter", "\"Monaco\", ui-monospace"));
    assert!(rt.find("settings-font-code-choice-Menlo").is_some());

    // 6. Esc restores the previous fonts exactly and keeps the comment draft.
    let esc = KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &esc, tx);
        s.poll_fonts(tx);
    });
    rt.frame(11.0 / 60.0);
    assert!(!rt.state.settings.open);
    assert_eq!(rt.font_families(), ("Inter", "ui-monospace"));
    let restored = code_style(&rt);
    assert_eq!((restored.size, restored.line_height), (12.0, 17.0));
    assert_eq!(style_of_text(&rt, "GlintDiff").size, 12.5);
    assert_eq!(rt.state.app_config.ui.fonts, FontConfig::default());
    assert_eq!(rt.state.composer_body.text, "in-progress draft");
    assert!(!cfg_path.exists(), "cancel must not write the config");

    // 7. "Reset fonts" resets only the fonts of the draft, keeping Theme, Animations, Diff, and
    //    unsaved text edits in other sections.
    rt.update(|s, _| {
        s.open_settings();
        s.settings.section = SettingsSection::Appearance;
        s.settings.draft.ui.theme = "nord".to_string();
        s.settings.draft.ui.animations.smooth_scroll = false;
        s.settings.draft.diff.context_lines = 7;
        s.settings.editor_command.text = "nvim +{line} {path}".to_string();
        s.step_font_setting(FontRole::Code, FontField::LineHeight, 2, true);
        s.choose_font_family(FontRole::Interface, "Georgia", true);
        s.reset_font_settings(true);
    });
    assert_eq!(rt.state.settings.draft.ui.fonts, FontConfig::default());
    assert_eq!(rt.state.settings.draft.ui.theme, "nord");
    assert!(!rt.state.settings.draft.ui.animations.smooth_scroll);
    assert_eq!(rt.state.settings.draft.diff.context_lines, 7);
    assert_eq!(
        rt.state.settings.draft.editor.command.as_deref(),
        Some("nvim +{line} {path}")
    );
    assert_eq!(rt.state.settings.editor_command.text, "nvim +{line} {path}");
    assert!(rt.state.fonts_ui.interface_family.text.is_empty());

    // 8. Save persists the fonts and keeps them applied after the dialog closes.
    rt.update(|s, tx| {
        s.step_font_setting(FontRole::Code, FontField::Size, 6, true);
        s.step_font_setting(FontRole::Code, FontField::LetterSpacing, 3, true);
        s.step_font_setting(FontRole::Code, FontField::BoldWeight, 1, true);
        s.choose_font_family(FontRole::Code, "Menlo", true);
        s.choose_font_family(FontRole::Interface, "Georgia", true);
        assert!(s.save_settings(true), "valid fonts should save");
        s.poll_fonts(tx);
    });
    rt.frame(12.0 / 60.0);
    assert!(!rt.state.settings.open);
    let reloaded = AppConfig::load_from(&cfg_path).expect("saved config loads cleanly");
    assert_eq!(reloaded.ui.fonts.code.family, "Menlo");
    assert_eq!(reloaded.ui.fonts.code.size, 15.0);
    assert!((reloaded.ui.fonts.code.letter_spacing - 0.3).abs() < 1e-6);
    assert_eq!(reloaded.ui.fonts.code.bold_weight, 700);
    assert_eq!(reloaded.ui.fonts.interface.family, "Georgia");
    assert_eq!(reloaded.ui.fonts, rt.state.app_config.ui.fonts);
    assert_eq!(
        rt.font_families(),
        ("\"Georgia\", Inter", "\"Menlo\", ui-monospace")
    );
    let saved = code_style(&rt);
    assert_eq!(saved.size, 15.0);
    assert!((saved.tracking - built_in.tracking - 0.3).abs() < 1e-6);

    // The saved file drives the next launch.
    let relaunched = font_app(&fx, reloaded);
    let mut rt2 = runtime(relaunched, true);
    rt2.update(|s, tx| {
        s.poll_fonts(tx);
    });
    rt2.frame(1.0 / 60.0);
    assert_eq!(code_style(&rt2).size, 15.0);
    assert_eq!(
        rt2.font_families(),
        ("\"Georgia\", Inter", "\"Menlo\", ui-monospace")
    );
}

#[test]
fn unknown_or_malformed_font_family_falls_back_without_error() {
    use glintdiff_core::config::AppConfig;

    let fx = create_fixture();
    let default_family = {
        let state = font_app(&fx, AppConfig::default());
        let rt = runtime(state, true);
        code_style(&rt).family
    };

    for family in [
        "Definitely Not Installed Mono 9000",
        "\"Unclosed quote, ,, ; {} <script>",
        ",,,",
    ] {
        let mut config = AppConfig::default();
        config.ui.fonts.code.family = family.to_string();
        config.ui.fonts.interface.family = family.to_string();
        assert!(
            config.validate(None).is_empty(),
            "an unknown family is not a validation error: {family:?}"
        );

        let state = font_app(&fx, config);
        assert!(state.startup_error.is_none());
        let mut rt = runtime(state, true);
        rt.update(|s, tx| {
            s.poll_fonts(tx);
        });
        rt.frame(1.0 / 60.0);
        rt.frame(2.0 / 60.0);

        assert!(rt.find("diff-pane").is_some());
        assert!(rt.state.startup_error.is_none());
        let shown = code_style(&rt);
        assert_eq!(
            shown.family, default_family,
            "{family:?} must render in the default code font"
        );
        assert_eq!((shown.size, shown.line_height), (12.0, 17.0));
    }
}

#[test]
fn extreme_font_sizes_render_every_scene() {
    use glintdiff_core::config::{
        AppConfig, MAX_CODE_FONT_SIZE, MAX_CODE_LINE_HEIGHT, MAX_FONT_LETTER_SPACING,
        MAX_INTERFACE_FONT_SIZE, MAX_INTERFACE_LINE_HEIGHT, MIN_CODE_FONT_SIZE,
        MIN_CODE_LINE_HEIGHT, MIN_FONT_LETTER_SPACING, MIN_INTERFACE_FONT_SIZE,
        MIN_INTERFACE_LINE_HEIGHT,
    };

    let fx = create_fixture();
    let mut smallest = AppConfig::default();
    smallest.ui.fonts.code.size = MIN_CODE_FONT_SIZE;
    smallest.ui.fonts.code.line_height = MIN_CODE_LINE_HEIGHT;
    smallest.ui.fonts.code.letter_spacing = MIN_FONT_LETTER_SPACING;
    smallest.ui.fonts.interface.size = MIN_INTERFACE_FONT_SIZE;
    smallest.ui.fonts.interface.line_height = MIN_INTERFACE_LINE_HEIGHT;
    smallest.ui.fonts.interface.letter_spacing = MIN_FONT_LETTER_SPACING;
    let mut largest = AppConfig::default();
    largest.ui.fonts.code.size = MAX_CODE_FONT_SIZE;
    largest.ui.fonts.code.line_height = MAX_CODE_LINE_HEIGHT;
    largest.ui.fonts.code.letter_spacing = MAX_FONT_LETTER_SPACING;
    largest.ui.fonts.interface.size = MAX_INTERFACE_FONT_SIZE;
    largest.ui.fonts.interface.line_height = MAX_INTERFACE_LINE_HEIGHT;
    largest.ui.fonts.interface.letter_spacing = MAX_FONT_LETTER_SPACING;

    for (name, config, code_size, code_line) in [
        ("smallest", smallest, 8.0, 8.0),
        ("largest", largest, 32.0, 80.0),
    ] {
        let state = font_app(&fx, config);
        let mut rt = runtime(state, true);
        let shown = code_style(&rt);
        assert_eq!((shown.size, shown.line_height), (code_size, code_line));

        for layout in [DiffLayoutMode::SideBySide, DiffLayoutMode::Unified] {
            rt.update(|s, _| s.diff_layout = layout);
            rt.frame(1.0 / 60.0);
            let (_, nav_y) = rt.find("file-navigator").expect("navigator");
            let (_, diff_y) = rt.find("diff-pane").expect("diff pane");
            assert!(
                nav_y < 820.0 && diff_y < 820.0,
                "{name}: panes must stay inside the window"
            );
        }
        for &(scene_name, setup) in workspace_scenes() {
            rt.update(|s, _| setup(s));
            rt.frame(1.0 / 60.0);
            assert!(
                rt.find("top-toolbar").is_some() && rt.find("diff-pane").is_some(),
                "{name} fonts: scene {scene_name} lost the workspace"
            );
        }
    }
}

#[test]
fn code_font_zoom_keys_keep_drafts_and_reading_position() {
    use glintdiff_core::config::AppConfig;

    let fx = create_fixture();
    let mut state = font_app(&fx, AppConfig::default());
    state.composer_body.text = "in-progress draft".to_string();
    let path = state.selected_path.clone().unwrap();
    assert!(state.active_diff_cursor.is_some());

    let mut rt = runtime(state, true);
    rt.update(|s, tx| {
        s.poll_fonts(tx);
    });
    assert!(
        rt.state.pending_scroll_key.is_none(),
        "launch must not move the viewport"
    );

    let chord = |ch: char| KeyEvent {
        key: Key::Command(ch),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    };

    // ⌘+ enlarges the code font by a point and keeps the cursor line in view.
    rt.update(|s, tx| {
        assert!(handle_key(s, &chord('='), tx));
        s.poll_fonts(tx);
    });
    assert_eq!(rt.state.app_config.ui.fonts.code.size, 13.0);
    assert!(rt.state.pending_scroll_key.is_some());
    rt.frame(1.0 / 60.0);
    assert_eq!(code_style(&rt).size, 13.0);
    assert_eq!(rt.state.selected_path.as_deref(), Some(path.as_str()));
    assert_eq!(rt.state.composer_body.text, "in-progress draft");
    assert!(
        rt.state
            .status_message
            .as_deref()
            .is_some_and(|m| m.contains("13 pt"))
    );

    rt.update(|s, tx| {
        assert!(handle_key(s, &chord('-'), tx));
        assert!(handle_key(s, &chord('-'), tx));
    });
    assert_eq!(rt.state.app_config.ui.fonts.code.size, 11.0);
    rt.update(|s, tx| {
        assert!(handle_key(s, &chord('0'), tx));
    });
    assert_eq!(rt.state.app_config.ui.fonts.code.size, 12.0);

    // The size never leaves its range.
    rt.update(|s, tx| {
        for _ in 0..40 {
            handle_key(s, &chord('+'), tx);
        }
    });
    assert_eq!(rt.state.app_config.ui.fonts.code.size, 32.0);
    rt.update(|s, tx| {
        for _ in 0..40 {
            handle_key(s, &chord('-'), tx);
        }
    });
    assert_eq!(rt.state.app_config.ui.fonts.code.size, 8.0);

    // While Settings is open the keys leave both the saved fonts and the draft alone.
    rt.update(|s, tx| {
        handle_key(s, &chord('0'), tx);
        s.open_settings();
        assert!(!handle_key(s, &chord('='), tx));
    });
    assert_eq!(rt.state.app_config.ui.fonts.code.size, 12.0);
    assert_eq!(rt.state.settings.draft.ui.fonts.code.size, 12.0);
}

// ── Settings change markers ──────────────────────────────────────────────────────────────────

/// An app launched without `--theme`, so nothing but the saved config decides its state.
fn app_without_cli_theme(fx: &Fixture, config: glintdiff_core::config::AppConfig) -> AppState {
    let mut gui_config = fx.config.clone();
    gui_config.cli_theme = None;
    AppState::from_config_with_app_config(
        gui_config,
        config,
        glintdiff_core::theme::ThemeRegistry::builtin(),
        false,
    )
}

fn click(rt: &mut Runtime<AppState>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("nothing to click at {key:?}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
}

/// Keys of every mounted element that marks a changed row.
fn change_marks(rt: &Runtime<AppState>) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.key)
        .filter(|key| key.ends_with("-marked"))
        .collect()
}

#[test]
fn fresh_config_has_no_markers_and_an_inactive_save() {
    use glintdiff_core::config::AppConfig;

    use crate::settings::SettingsSection;

    let fx = create_fixture();
    let mut rt = runtime(app_without_cli_theme(&fx, AppConfig::default()), true);
    rt.update(|s, _| s.open_settings());
    rt.frame(1.0 / 60.0);

    assert_eq!(
        text_of_key(&rt, "settings-summary"),
        "0 modified · 0 unsaved"
    );
    assert_eq!(text_of_key(&rt, "settings-save-label"), "Save");
    assert!(!rt.state.settings.is_dirty());
    for (i, section) in SettingsSection::ALL.into_iter().enumerate() {
        rt.update(|s, _| s.settings.section = section);
        rt.frame((2 + i) as f64 / 60.0);
        assert!(change_marks(&rt).is_empty(), "{section:?}");
        assert!(rt.find(&format!("{}-badge", section.key_id())).is_none());
        assert!(rt.find(&format!("{}-unsaved", section.key_id())).is_none());
    }

    // "Modified only" with nothing modified says so instead of showing an empty pane.
    click(&mut rt, "settings-modified-only");
    rt.frame(10.0 / 60.0);
    assert!(rt.state.settings.modified_only);
    assert!(rt.find("settings-search-empty").is_some());
    assert!(rt.find("settings-diff-ws").is_none());
}

#[test]
fn rows_are_marked_counted_reset_and_reverted_one_at_a_time() {
    use glintdiff_core::config::AppConfig;
    use glintdiff_core::font_settings::{FontField, FontRole};
    use glintdiff_core::settings_changes::Counts;

    use crate::settings::SettingsSection;

    let fx = create_fixture();
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("glintdiff").join("config.toml");
    let mut state = app_without_cli_theme(&fx, AppConfig::default());
    state.settings.config_path_override = Some(cfg_path.clone());
    state.fonts_ui.catalog = test_font_catalog();
    let mut rt = runtime(state, true);

    // 1. Changing a value marks its row Unsaved and updates every count at once.
    rt.update(|s, _| {
        s.open_settings();
        s.settings.section = SettingsSection::Appearance;
        s.step_font_setting(FontRole::Code, FontField::Size, 4, true);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(change_marks(&rt), ["settings-font-code-size-marked"]);
    assert!(rt.find("settings-font-code-size-bar").is_some());
    assert_eq!(
        text_of_key(&rt, "settings-font-code-size-state-text"),
        "✱ Unsaved · was 12 pt"
    );
    assert_eq!(
        text_of_key(&rt, "settings-summary"),
        "0 modified · 1 unsaved"
    );
    assert_eq!(text_of_key(&rt, "settings-save-label"), "Save (1)");
    assert_eq!(text_of_key(&rt, "settings-nav-appearance-unsaved"), "✱1");
    assert!(rt.find("settings-nav-appearance-badge").is_none());

    // 2. Saving turns it into Modified, shown on the next open.
    rt.update(|s, _| {
        assert!(s.save_settings(true));
        s.open_settings();
        s.settings.section = SettingsSection::Appearance;
    });
    rt.frame(2.0 / 60.0);
    assert_eq!(
        text_of_key(&rt, "settings-font-code-size-state-text"),
        "● Modified"
    );
    assert_eq!(
        text_of_key(&rt, "settings-summary"),
        "1 modified · 0 unsaved"
    );
    assert_eq!(text_of_key(&rt, "settings-save-label"), "Save");
    assert_eq!(text_of_key(&rt, "settings-nav-appearance-badge"), "1");
    assert!(rt.find("settings-nav-appearance-unsaved").is_none());
    assert!(rt.find("settings-font-code-size-revert").is_none());

    // 3. Per-setting reset restores only that setting, with live preview.
    //    Scroll down into the Fonts subsection inside Appearance & UI to click its controls.
    rt.update(|s, _| s.step_font_setting(FontRole::Interface, FontField::Size, 2, true));
    rt.frame(3.0 / 60.0);
    click_shown(&mut rt, "settings-font-code-size-reset");
    assert_eq!(rt.state.settings.draft.ui.fonts.code.size, 12.0);
    assert_eq!(rt.state.settings.draft.ui.fonts.interface.size, 13.5);
    assert_eq!(code_style(&rt).size, 12.0, "reset previews live");
    assert_eq!(
        text_of_key(&rt, "settings-font-code-size-state-text"),
        "✱ Unsaved · will reset to default on save"
    );
    assert!(rt.find("settings-font-code-size-reset").is_none());
    assert_eq!(text_of_key(&rt, "settings-save-label"), "Save (2)");

    // 4. "Revert" restores only that setting's saved value.
    click_shown(&mut rt, "settings-font-code-size-revert");
    assert_eq!(rt.state.settings.draft.ui.fonts.code.size, 14.0);
    assert_eq!(rt.state.settings.draft.ui.fonts.interface.size, 13.5);
    assert_eq!(
        text_of_key(&rt, "settings-font-code-size-state-text"),
        "● Modified"
    );
    assert_eq!(
        text_of_key(&rt, "settings-font-interface-size-state-text"),
        "✱ Unsaved · was 12.5 pt"
    );
    assert_eq!(
        text_of_key(&rt, "settings-summary"),
        "1 modified · 1 unsaved"
    );
    assert_eq!(text_of_key(&rt, "settings-nav-appearance-badge"), "1");
    assert_eq!(text_of_key(&rt, "settings-nav-appearance-unsaved"), "✱1");

    // 5. "Modified only" hides default rows across sections and combines with search.
    click(&mut rt, "settings-modified-only");
    rt.frame(6.0 / 60.0);
    assert!(rt.find("settings-font-code-size").is_some());
    assert!(rt.find("settings-font-interface-size").is_some());
    assert!(rt.find("settings-font-code-line-height").is_none());
    assert!(rt.find("settings-font-code-preview").is_none());
    assert!(rt.find("settings-diff-ws").is_none());
    rt.update(|s, _| s.settings.search_query.text = "interface".to_string());
    rt.frame(7.0 / 60.0);
    assert!(rt.find("settings-font-interface-size").is_some());
    assert!(rt.find("settings-font-code-size").is_none());
    // Typing the state finds the same rows without the toggle.
    rt.update(|s, _| {
        s.settings.modified_only = false;
        s.settings.search_query.text = "unsaved".to_string();
    });
    rt.frame(8.0 / 60.0);
    assert!(rt.find("settings-font-interface-size").is_some());
    assert!(rt.find("settings-font-code-size").is_none());
    rt.update(|s, _| s.settings.search_query.text = "modified".to_string());
    rt.frame(9.0 / 60.0);
    assert!(rt.find("settings-font-interface-size").is_some());
    assert!(rt.find("settings-font-code-size").is_some());
    assert!(rt.find("settings-font-code-line-height").is_none());

    // 6. Section reset on Appearance resets Theme & Window, Fonts, and Animations, leaving Diff alone;
    //    Esc still discards every unsaved edit.
    rt.update(|s, _| {
        s.settings.search_query.text.clear();
        s.settings.section = SettingsSection::Diff;
        s.settings.draft.diff.soft_wrap = true;
        s.settings.draft.ui.animations.smooth_scroll = false;
        s.apply_settings_live_preview(true);
        s.settings.section = SettingsSection::Appearance;
    });
    rt.frame(10.0 / 60.0);
    click(&mut rt, "settings-reset-section-btn");
    rt.frame(11.0 / 60.0);
    assert_eq!(
        rt.state.settings.draft.ui.fonts,
        glintdiff_core::config::FontConfig::default()
    );
    assert_eq!(
        rt.state.settings.draft.ui.animations,
        glintdiff_core::config::AnimationConfig::default()
    );
    assert!(rt.state.settings.draft.diff.soft_wrap);
    assert_eq!(
        rt.state.settings.changes().total(),
        Counts {
            modified: 0,
            unsaved: 2
        }
    );
    let esc = KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &esc, tx);
    });
    assert!(!rt.state.settings.open);
    assert_eq!(rt.state.app_config.ui.fonts.code.size, 14.0);
    assert!(!rt.state.app_config.diff.soft_wrap);
}

#[test]
fn loaded_config_is_modified_in_every_section_and_session_overrides_are_labelled() {
    use glintdiff_core::config::{AnimationMode, AppConfig, McpServerConfig};

    use crate::settings::SettingsSection;

    let fx = create_fixture();
    let mut cfg = AppConfig::default();
    cfg.ui.inspector_open = true;
    cfg.ui.fonts.code.family = "Menlo".to_string();
    cfg.ui.animations.mode = AnimationMode::Off;
    cfg.diff.side_by_side_min_cols = 140;
    cfg.editor.command = Some("code --goto {path}:{line}".to_string());
    cfg.github.host = Some("ghe.example.com".to_string());
    cfg.mcp_servers.insert(
        "linear".to_string(),
        McpServerConfig::Stdio {
            command: "linear-mcp".to_string(),
            args: Vec::new(),
            env: Default::default(),
        },
    );
    // The fixture launches with `--theme auto`; `w` is pressed before opening Settings.
    let mut state = font_app(&fx, cfg.clone());
    state.fonts_ui.catalog = test_font_catalog();
    assert_eq!(state.theme_spec, "auto");
    state.diff_opts.ignore_whitespace = true;
    let mut rt = runtime(state, true);
    rt.update(|s, _| s.open_settings());
    rt.frame(1.0 / 60.0);

    assert_eq!(
        text_of_key(&rt, "settings-summary"),
        "7 modified · 2 unsaved"
    );
    // Neither was changed in the dialog: Save would write them, so they are unsaved, but
    // they are labelled as session overrides rather than edits.
    assert_eq!(
        text_of_key(&rt, "settings-theme-state-text"),
        "✱ Session override · saved is dark"
    );
    // Inspector, font family, and animation mode all roll up into Appearance & UI (3 modified + 1 unsaved).
    assert_eq!(text_of_key(&rt, "settings-nav-appearance-badge"), "3");
    assert_eq!(text_of_key(&rt, "settings-nav-appearance-unsaved"), "✱1");
    for (i, (section, marked)) in [
        (
            SettingsSection::Appearance,
            "settings-toggle-inspector-marked",
        ),
        (
            SettingsSection::Appearance,
            "settings-font-code-family-marked",
        ),
        (SettingsSection::Appearance, "settings-anim-mode-marked"),
        (SettingsSection::Diff, "settings-sbs-cols-marked"),
        (SettingsSection::Editor, "settings-editor-command-marked"),
        (SettingsSection::Providers, "settings-github-host-marked"),
    ]
    .into_iter()
    .enumerate()
    {
        rt.update(|s, _| s.settings.section = section);
        rt.frame((2 + i) as f64 / 60.0);
        assert!(rt.find(marked).is_some(), "{section:?} is missing {marked}");
        assert!(
            rt.find(&format!("{}-badge", section.key_id())).is_some(),
            "{section:?} has no sidebar badge"
        );
    }

    // A config table entry without an editor still gets a row, so the counts add up.
    assert_eq!(
        text_of_key(&rt, "settings-entry-mcp-server-linear-state-text"),
        "● Modified · defined in config.toml"
    );
    assert_eq!(text_of_key(&rt, "settings-nav-providers-badge"), "2");

    rt.update(|s, _| s.settings.section = SettingsSection::Diff);
    rt.frame(9.0 / 60.0);
    assert_eq!(
        text_of_key(&rt, "settings-diff-ws-state-text"),
        "✱ Session override · saved is Off"
    );
    assert_eq!(text_of_key(&rt, "settings-save-label"), "Save (2)");
    assert_eq!(text_of_key(&rt, "settings-nav-diff-unsaved"), "✱1");

    // Reverting it drops the override for that row only.
    click(&mut rt, "settings-diff-ws-revert");
    rt.frame(10.0 / 60.0);
    assert!(!rt.state.diff_opts.ignore_whitespace);
    assert!(rt.find("settings-diff-ws-marked").is_none());
    assert_eq!(
        text_of_key(&rt, "settings-summary"),
        "7 modified · 1 unsaved"
    );
    rt.update(|s, _| s.settings.section = SettingsSection::Appearance);
    rt.frame(10.5 / 60.0);
    click(&mut rt, "settings-theme-revert");
    rt.frame(10.8 / 60.0);
    assert_eq!(rt.state.theme_spec, "dark");
    assert_eq!(rt.state.settings.draft, cfg);
    assert!(!rt.state.settings.is_dirty());

    // Removing the entry is one pending removal, and can be reverted.
    rt.update(|s, _| s.settings.section = SettingsSection::Providers);
    rt.frame(11.0 / 60.0);
    click(&mut rt, "settings-entry-mcp-server-linear-reset");
    rt.frame(12.0 / 60.0);
    assert!(rt.state.settings.draft.mcp_servers.is_empty());
    assert_eq!(
        text_of_key(&rt, "settings-entry-mcp-server-linear-state-text"),
        "✱ Unsaved · will be removed on save"
    );
    click(&mut rt, "settings-entry-mcp-server-linear-revert");
    rt.frame(13.0 / 60.0);
    assert_eq!(rt.state.settings.draft, cfg);
}

#[test]
fn assistant_tab_streams_drafts_citations_and_shared_settings() {
    use glintdiff_core::assistant::{AssistantEvent, ChatEntry, ToolStatus};
    use glintdiff_core::assistant_setup::{self, AssistantField};
    use glintdiff_core::config::{AppConfig, AssistantBackend};
    use glintdiff_core::theme::ThemeRegistry;

    use crate::InspectorTab;

    let fx = create_fixture();
    let press_shift_a = |rt: &mut Runtime<AppState>| {
        let ev = KeyEvent {
            key: Key::Text("A".into()),
            mods: Mods::default(),
        };
        rt.update(|s, tx| {
            handle_key(s, &ev, tx);
        });
        rt.frame(1.0 / 60.0);
    };

    // 1. Assistant off: the tab explains how to enable it and nothing is sent anywhere.
    let state = AppState::from_config_with_app_config(
        fx.config.clone(),
        AppConfig::default(),
        ThemeRegistry::builtin(),
        false,
    );
    let mut rt = runtime(state, true);
    press_shift_a(&mut rt);
    assert!(rt.state.inspector_open);
    assert_eq!(rt.state.inspector_tab, InspectorTab::Assistant);
    for key in [
        "tab-assistant",
        "assistant-body",
        "assistant-empty",
        "assistant-input",
        "assistant-quick-file",
    ] {
        assert!(rt.find(key).is_some(), "missing {key} with assistant off");
    }
    rt.update(|s, _| {
        assert!(!s.ask_assistant("hi"));
    });
    assert!(rt.state.assistant.entries.is_empty());
    assert!(!rt.state.assistant_runner.is_busy());
    assert!(
        rt.state
            .status_message
            .as_deref()
            .unwrap()
            .contains("assistant is off")
    );

    // 2. Enabled: questions carry the review context for what is focused.
    let mut cfg = AppConfig::default();
    cfg.assistant.backend = AssistantBackend::ClaudeCode;
    let state = AppState::from_config_with_app_config(
        fx.config.clone(),
        cfg,
        ThemeRegistry::builtin(),
        false,
    );
    let mut rt = runtime(state, true);
    let ctx = rt.state.assistant_context();
    assert_eq!(ctx.branch, "feat/safe-discount");
    assert_eq!(ctx.focused_path.as_deref(), Some("src/pricing.rs"));
    assert!(ctx.render().contains("Focused file: src/pricing.rs"));
    assert!(
        rt.state
            .filtered_palette_entries()
            .iter()
            .any(|e| e.label == "Ask Review Assistant")
    );

    // 3. Streamed progress (fed directly, without a model) renders as transcript rows,
    //    tool pills, and an activity line, and never changes the focused file.
    let focused_before = rt.state.selected_path.clone();
    rt.update(|s, _| {
        s.inspector_open = true;
        s.inspector_tab = InspectorTab::Assistant;
        s.assistant.begin_turn("Is this safe?");
        s.assistant.apply(&AssistantEvent::ToolCallStarted {
            id: "t1".into(),
            name: "get_file_diff".into(),
            summary: "get_file_diff src/pricing.rs".into(),
        });
    });
    rt.frame(1.0 / 60.0);
    for key in [
        "assistant-user-0",
        "assistant-tool-1",
        "assistant-activity",
        "assistant-stop",
    ] {
        assert!(rt.find(key).is_some(), "missing {key} while answering");
    }
    rt.update(|s, _| {
        s.assistant.apply(&AssistantEvent::ToolCallFinished {
            id: "t1".into(),
            is_error: false,
        });
        s.assistant
            .apply(&AssistantEvent::TextDelta("Looks fine, see ".into()));
        s.assistant
            .apply(&AssistantEvent::TextDelta("src/pricing.rs:2.".into()));
        s.assistant.finish(None);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("assistant-answer-2").is_some());
    assert!(rt.find("assistant-activity").is_none());
    assert!(
        rt.find("assistant-cite-0").is_some(),
        "citation chip for src/pricing.rs:2"
    );
    assert_eq!(
        rt.state.assistant.entries[1],
        ChatEntry::Tool {
            id: "t1".into(),
            summary: "get_file_diff src/pricing.rs".into(),
            status: ToolStatus::Done
        }
    );
    assert_eq!(rt.state.selected_path, focused_before);

    // 4. Draft comments proposed by an agent stay drafts until the reviewer accepts them.
    let draft = |body: &str, blocking: bool| NewComment {
        session_id: rt.state.workspace.as_ref().unwrap().session.id,
        path: Some("src/pricing.rs".into()),
        anchor_kind: AnchorKind::Line,
        side: DiffSide::New,
        start_line: Some(2),
        end_line: Some(2),
        hunk_hash: None,
        label: "question".into(),
        blocking,
        body: body.into(),
        snippet: None,
    };
    let store = &rt.state.workspace.as_ref().unwrap().store;
    let first = store
        .add_comment_proposal(&draft("Should this saturate?", false), "assistant")
        .unwrap();
    let second = store
        .add_comment_proposal(&draft("Rename?", true), "assistant")
        .unwrap();
    rt.update(|s, _| s.refresh_entries());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.assistant.proposals.len(), 2);
    assert!(rt.state.all_comments.is_empty());
    assert!(
        rt.find(&format!("assistant-proposal-accept-{}", first.id))
            .is_some()
    );
    assert!(
        rt.find(&format!("assistant-proposal-dismiss-{}", second.id))
            .is_some()
    );

    // A draft names its tag as the composer does, without brackets.
    assert_eq!(
        text_of_key(&rt, &format!("assistant-proposal-tag-{}", first.id)),
        "Question"
    );
    // Only a draft that blocks says so, in words.
    assert!(
        rt.find(&format!("assistant-proposal-blocking-{}", first.id))
            .is_none()
    );
    assert_eq!(
        text_of_key(&rt, &format!("assistant-proposal-blocking-{}", second.id)),
        "Blocking"
    );

    rt.update(|s, _| s.accept_proposal(first.id));
    rt.update(|s, _| s.dismiss_proposal(second.id));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.assistant.proposals.is_empty());
    assert_eq!(rt.state.all_comments.len(), 1);
    assert_eq!(rt.state.all_comments[0].body, "Should this saturate?");
    assert_eq!(rt.state.all_comments[0].label, "question");

    // 5. Clearing empties the transcript.
    rt.update(|s, _| s.clear_assistant());
    rt.frame(1.0 / 60.0);
    assert!(rt.state.assistant.entries.is_empty());
    assert!(rt.find("assistant-empty").is_some());

    // 6. Settings renders the same setup form as the TUI and writes the same config.
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("config.toml");
    rt.update(|s, _| {
        s.settings.config_path_override = Some(cfg_path.clone());
        s.open_settings();
        s.settings.section = crate::settings::SettingsSection::Assistant;
    });
    rt.frame(1.0 / 60.0);
    for key in [
        "settings-nav-assistant",
        "settings-assistant-backend",
        "settings-assistant-claude-command",
        "settings-assistant-claude-model",
        "settings-assistant-persist-history",
        "settings-assistant-help",
    ] {
        assert!(rt.find(key).is_some(), "missing {key}");
    }
    assert!(rt.find("settings-assistant-openai-model").is_none());

    rt.update(|s, _| {
        assistant_setup::set_choice_index(
            &mut s.settings.draft.assistant,
            AssistantField::Backend,
            3,
        );
        s.revalidate_settings();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-assistant-openai-model").is_some());
    assert!(rt.find("settings-assistant-openai-api-key").is_some());
    assert!(rt.find("settings-assistant-claude-command").is_none());
    assert!(
        rt.find("settings-assistant-problem").is_some(),
        "missing model must be flagged"
    );

    // A raw key typed into the secret-reference field blocks saving.
    rt.update(|s, _| {
        s.settings
            .assistant_edits
            .entry(AssistantField::OpenAiModel)
            .or_default()
            .text = "llama3.3".into();
        s.settings
            .assistant_edits
            .entry(AssistantField::OpenAiApiKey)
            .or_default()
            .text = "sk-raw-secret".into();
        s.settings.sync_draft_from_text_edits();
        s.revalidate_settings();
        assert!(!s.save_settings(true));
    });
    assert!(rt.state.settings.open);
    assert!(!cfg_path.exists());

    rt.update(|s, _| {
        s.settings
            .assistant_edits
            .entry(AssistantField::OpenAiApiKey)
            .or_default()
            .text = "OPENROUTER_API_KEY".into();
        s.settings
            .assistant_edits
            .entry(AssistantField::OpenAiBaseUrl)
            .or_default()
            .text = "https://openrouter.ai/api/v1".into();
        s.settings.sync_draft_from_text_edits();
        assert!(s.save_settings(true));
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-assistant-problem").is_none());
    let saved = AppConfig::load_from(&cfg_path).unwrap();
    assert_eq!(saved.assistant.backend, AssistantBackend::OpenAi);
    assert_eq!(saved.assistant.openai.model, "llama3.3");
    assert_eq!(
        saved.assistant.openai.api_key_env.as_deref(),
        Some("OPENROUTER_API_KEY")
    );
    assert_eq!(
        rt.state.app_config.assistant.backend,
        AssistantBackend::OpenAi
    );
    let raw = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(!raw.contains("sk-"), "no raw key may be written to config");
}

#[test]
fn assistant_rows_are_marked_and_reset_like_any_other_setting() {
    use glintdiff_core::config::{AppConfig, AssistantBackend};

    use crate::settings::SettingsSection;

    let fx = create_fixture();
    let mut cfg = AppConfig::default();
    cfg.assistant.backend = AssistantBackend::ClaudeCode;
    cfg.assistant.claude_code.model = Some("opus".to_string());
    let mut rt = runtime(app_without_cli_theme(&fx, cfg), true);
    rt.update(|s, _| {
        s.open_settings();
        s.settings.section = SettingsSection::Assistant;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        change_marks(&rt),
        [
            "settings-assistant-backend-marked",
            "settings-assistant-claude-model-marked"
        ]
    );
    assert_eq!(text_of_key(&rt, "settings-nav-assistant-badge"), "2");
    assert_eq!(
        text_of_key(&rt, "settings-summary"),
        "2 modified · 0 unsaved"
    );

    // Resetting the model clears its input too, and leaves the backend alone.
    click(&mut rt, "settings-assistant-claude-model-reset");
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.settings.draft.assistant.claude_code.model, None);
    assert_eq!(
        rt.state.settings.draft.assistant.backend,
        AssistantBackend::ClaudeCode
    );
    assert_eq!(
        text_of_key(&rt, "settings-assistant-claude-model-state-text"),
        "✱ Unsaved · will reset to default on save"
    );
    assert_eq!(text_of_key(&rt, "settings-save-label"), "Save (1)");
}

#[test]
fn acp_agent_backend_offers_presets_and_saves_the_command() {
    use glintdiff_core::assistant_setup::AssistantField;
    use glintdiff_core::config::{AppConfig, AssistantBackend};

    use crate::settings::SettingsSection;

    let fx = create_fixture();
    let mut cfg = AppConfig::default();
    cfg.assistant.backend = AssistantBackend::Acp;
    let mut rt = runtime(app_without_cli_theme(&fx, cfg), true);
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("config.toml");
    rt.update(|s, _| {
        s.settings.config_path_override = Some(cfg_path.clone());
        s.open_settings();
        s.settings.section = SettingsSection::Assistant;
    });
    rt.frame(1.0 / 60.0);
    for key in [
        "settings-assistant-backend",
        "settings-assistant-acp-agent",
        "settings-assistant-acp-command",
        "settings-assistant-acp-model",
        "settings-assistant-persist-history",
        "settings-assistant-help",
    ] {
        assert!(rt.find(key).is_some(), "missing {key}");
    }
    assert!(rt.find("settings-assistant-claude-command").is_none());
    // No command yet: setup is flagged and saving is refused.
    assert!(rt.find("settings-assistant-problem").is_some());
    rt.update(|s, _| assert!(!s.save_settings(true)));
    assert!(!cfg_path.exists());

    // Picking the opencode preset fills in the command input as well as the draft.
    click(&mut rt, "settings-assistant-acp-agent/segment1");
    rt.frame(2.0 / 60.0);
    assert_eq!(
        rt.state.settings.draft.assistant.acp.command,
        "opencode acp"
    );
    assert_eq!(
        rt.state.settings.assistant_edits[&AssistantField::AcpCommand].text,
        "opencode acp"
    );
    assert!(rt.find("settings-assistant-problem").is_none());

    // Typing a model and saving round-trips through config.toml.
    rt.update(|s, _| {
        s.settings
            .assistant_edits
            .entry(AssistantField::AcpModel)
            .or_default()
            .text = "gemini-4-neon".into();
        s.settings.sync_draft_from_text_edits();
        s.revalidate_settings();
        assert!(s.save_settings(true));
    });
    let saved = AppConfig::load_from(&cfg_path).unwrap();
    assert_eq!(saved.assistant.backend, AssistantBackend::Acp);
    assert_eq!(saved.assistant.acp.command, "opencode acp");
    assert_eq!(saved.assistant.acp.model.as_deref(), Some("gemini-4-neon"));
    assert_eq!(
        rt.state.app_config.assistant.summary(),
        "ACP · opencode · gemini-4-neon"
    );
}

/// GitHub Copilot is offered where GlintDiff can start it outside the repository: the segment
/// comes from the shared form and fills in the command with the flag that leaves it the review
/// tools only.
#[cfg(unix)]
#[test]
fn copilot_preset_fills_in_the_command() {
    use glintdiff_core::assistant_setup::AssistantField;
    use glintdiff_core::config::{AppConfig, AssistantBackend, COPILOT_ACP_COMMAND};

    use crate::settings::SettingsSection;

    let fx = create_fixture();
    let mut cfg = AppConfig::default();
    cfg.assistant.backend = AssistantBackend::Acp;
    let mut rt = runtime(app_without_cli_theme(&fx, cfg), true);
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("config.toml");
    rt.update(|s, _| {
        s.settings.config_path_override = Some(cfg_path.clone());
        s.open_settings();
        s.settings.section = SettingsSection::Assistant;
    });
    rt.frame(1.0 / 60.0);

    // agy, opencode, Gemini, Claude, Grok, Copilot, Codex, then Custom.
    click(&mut rt, "settings-assistant-acp-agent/segment5");
    rt.frame(2.0 / 60.0);
    assert_eq!(
        rt.state.settings.draft.assistant.acp.command,
        COPILOT_ACP_COMMAND
    );
    assert_eq!(
        rt.state.settings.assistant_edits[&AssistantField::AcpCommand].text,
        "copilot --acp --stdio --available-tools=glintdiff"
    );
    assert!(rt.find("settings-assistant-problem").is_none());
    assert!(rt.find("settings-assistant-acp-agent/segment7").is_some());
    assert!(rt.find("settings-assistant-acp-agent/segment8").is_none());

    rt.update(|s, _| assert!(s.save_settings(true)));
    let saved = AppConfig::load_from(&cfg_path).unwrap();
    assert_eq!(saved.assistant.acp.command, COPILOT_ACP_COMMAND);
    assert_eq!(
        rt.state.app_config.assistant.summary(),
        "ACP · GitHub Copilot"
    );
}

/// Codex is offered through its ACP adapter where GlintDiff can start it outside the
/// repository: the segment comes from the shared form and fills in the adapter's command.
#[cfg(unix)]
#[test]
fn codex_preset_fills_in_the_adapter_command() {
    use glintdiff_core::assistant_setup::AssistantField;
    use glintdiff_core::config::{AppConfig, AssistantBackend, CODEX_ACP_COMMAND};

    use crate::settings::SettingsSection;

    let fx = create_fixture();
    let mut cfg = AppConfig::default();
    cfg.assistant.backend = AssistantBackend::Acp;
    let mut rt = runtime(app_without_cli_theme(&fx, cfg), true);
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("config.toml");
    rt.update(|s, _| {
        s.settings.config_path_override = Some(cfg_path.clone());
        s.open_settings();
        s.settings.section = SettingsSection::Assistant;
    });
    rt.frame(1.0 / 60.0);

    click(&mut rt, "settings-assistant-acp-agent/segment6");
    rt.frame(2.0 / 60.0);
    assert_eq!(
        rt.state.settings.draft.assistant.acp.command,
        CODEX_ACP_COMMAND
    );
    assert_eq!(
        rt.state.settings.assistant_edits[&AssistantField::AcpCommand].text,
        "codex-acp"
    );
    assert!(rt.find("settings-assistant-problem").is_none());

    rt.update(|s, _| assert!(s.save_settings(true)));
    let saved = AppConfig::load_from(&cfg_path).unwrap();
    assert_eq!(saved.assistant.acp.command, CODEX_ACP_COMMAND);
    assert_eq!(
        rt.state.app_config.assistant.summary(),
        "ACP · Codex (ACP adapter)"
    );
}

/// The resource script the build script embeds on Windows; `prepare` is for build scripts only.
#[allow(dead_code)]
#[path = "../../../packaging/windows/resources.rs"]
mod windows_resources;

#[test]
fn desktop_entry_and_icon_resource_match_the_app_identity() {
    // A Linux desktop pairs a window with its desktop entry (and so its icon) by application
    // id: the entry's file name on Wayland, `StartupWMClass` on X11.
    let entry_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../packaging/linux")
        .join(format!("{}.desktop", crate::APP_ID));
    let entry = std::fs::read_to_string(&entry_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", entry_path.display()));
    let value = |key: &str| {
        entry
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .unwrap_or_else(|| panic!("{key} missing from the desktop entry"))
    };
    assert_eq!(entry.lines().next(), Some("[Desktop Entry]"));
    assert_eq!(value("Type"), "Application");
    assert_eq!(value("Name"), "GlintDiff");
    assert_eq!(value("Exec"), "glintdiff-gui");
    assert_eq!(value("Icon"), crate::APP_ID);
    assert_eq!(value("StartupWMClass"), crate::APP_ID);
    assert_eq!(value("Categories"), "Development;");
    assert_eq!(value("Terminal"), "false");

    // The window icon on Windows is loaded from the resource the build script embeds.
    assert_eq!(
        crate::WINDOWS_ICON_RESOURCE,
        windows_resources::ICON_RESOURCE_ID
    );

    // The build script takes the fallback version from this crate and `--version` takes it from
    // `glintdiff-core`, which is in the other workspace: the two must not drift apart.
    assert_eq!(
        windows_resources::app_version(option_env!("GLINTDIFF_VERSION"), env!("CARGO_PKG_VERSION")),
        glintdiff_core::APP_VERSION
    );
}

#[test]
fn macos_bundle_info_plist_matches_the_app_identity() {
    // `packaging/macos/package.sh` copies this template into GlintDiff.app and stamps the
    // versions, so everything else in it has to be right as committed.
    let plist_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/macos/Info.plist");
    let plist = std::fs::read_to_string(&plist_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", plist_path.display()));
    let value = |key: &str| {
        let after_key = plist
            .split_once(&format!("<key>{key}</key>"))
            .unwrap_or_else(|| panic!("{key} missing from Info.plist"))
            .1;
        let start = after_key.find("<string>").expect("a string value") + "<string>".len();
        let end = after_key.find("</string>").expect("a string value");
        &after_key[start..end]
    };
    // macOS starts the file in `Contents/MacOS` with this name: the binary cargo builds.
    assert_eq!(value("CFBundleExecutable"), env!("CARGO_PKG_NAME"));
    assert_eq!(value("CFBundleName"), "GlintDiff");
    assert_eq!(value("CFBundleDisplayName"), "GlintDiff");
    assert_eq!(value("CFBundleIdentifier"), "dev.niklasfp.glintdiff");
    assert_eq!(value("CFBundlePackageType"), "APPL");
    assert_eq!(value("CFBundleIconFile"), "AppIcon");
    assert_eq!(
        value("NSHumanReadableCopyright"),
        windows_resources::LEGAL_COPYRIGHT
    );
}

#[test]
fn a_start_without_the_shell_environment_says_so_in_the_status_bar() {
    use crate::login_env::{Failure, TIMEOUT, failure_notice};

    let open = |theme: Option<&str>| {
        AppState::from_config_with_app_config(
            GuiConfig {
                repo_path: tempfile::tempdir().unwrap().path().to_path_buf(),
                cli_base: None,
                target: DiffTarget::BranchAndWorkingTree,
                cli_theme: theme.map(ToString::to_string),
                open_pr: None,
                view: WorkspaceView::Review,
            },
            glintdiff_core::config::AppConfig::default(),
            glintdiff_core::theme::ThemeRegistry::builtin(),
            false,
        )
    };
    let status_bar = |state: AppState| {
        let rt = runtime(state, true);
        rt.elements()
            .into_iter()
            .filter_map(|e| e.text)
            .any(|text| text.starts_with("Shell environment not read: /bin/zsh did not answer"))
    };
    let notice = failure_notice(
        std::ffi::OsStr::new("/bin/zsh"),
        &Failure::TimedOut(TIMEOUT),
    );

    // The start from Finder that this is for has no repository, and still shows the notice.
    let state = open(None)
        .with_startup_notice(Some(notice.clone()))
        .without_repo_argument();
    assert!(state.no_repository);
    assert_eq!(state.status_message.as_deref(), Some(notice.as_str()));
    assert!(status_bar(state));

    // It is not hidden by what startup itself had to say, such as an unknown theme.
    let warned = open(Some("no-such-theme"));
    assert!(warned.status_message.is_some());
    let state = warned.with_startup_notice(Some(notice.clone()));
    assert_eq!(state.status_message.as_deref(), Some(notice.as_str()));

    // With the environment read, or nothing to read, the status bar is as it was.
    let warned = open(Some("no-such-theme"));
    let before = warned.status_message.clone();
    assert_eq!(warned.with_startup_notice(None).status_message, before);
    assert!(!status_bar(open(None).with_startup_notice(None)));
}

#[cfg(unix)]
#[test]
fn settings_from_before_the_move_on_macos_are_used_named_and_saved_to_the_new_file() {
    use glintdiff_core::config::AppConfig;
    use glintdiff_core::config_paths::{ConfigPaths, PathEnv, Platform};

    use crate::login_env::{Failure, TIMEOUT, failure_notice};

    const NOTICE: &str = "Settings now live in ~/.config/glintdiff/config.toml; they are read \
                          from ~/Library/Application Support/glintdiff/config.toml until you \
                          save in Settings (the old file is kept).";

    // A Mac that saved its settings before they moved: a `config.toml` and a theme in
    // `~/Library/Application Support/glintdiff/`, under a scratch home directory. The paths
    // are resolved for macOS on whatever host runs the test.
    let home = tempfile::tempdir().unwrap();
    let old_dir = home.path().join("Library/Application Support/glintdiff");
    std::fs::create_dir_all(old_dir.join("themes")).unwrap();
    let old_file = old_dir.join("config.toml");
    let old_text = "[ui]\ntheme = \"oceanic\"\n\n[diff]\ncontext_lines = 7\n";
    std::fs::write(&old_file, old_text).unwrap();
    std::fs::write(
        old_dir.join("themes/oceanic.toml"),
        "extends = \"dark\"\nlabel = \"Oceanic Deep\"\n\n[chrome]\nbg = \"#102030\"\n",
    )
    .unwrap();
    let new_file = home.path().join(".config/glintdiff/config.toml");
    let paths = ConfigPaths::from_env(&PathEnv {
        platform: Platform::MacOs,
        home: Some(home.path().to_path_buf()),
        ..PathEnv::default()
    });

    // No `--theme`: the theme is the configured one.
    let fx = create_fixture();
    let config = GuiConfig {
        cli_theme: None,
        ..fx.config.clone()
    };
    let open = || AppState::from_config_at(config.clone(), &paths, false);
    let shows = |rt: &Runtime<AppState>, text: &str| {
        rt.elements()
            .into_iter()
            .any(|e| !e.exiting && e.text.as_deref() == Some(text))
    };

    // Nothing appears reset: the start runs with the old file and the old themes directory.
    // A headless render stops here and says nothing in its picture.
    let headless = open();
    assert!(
        headless.startup_error.is_none(),
        "{:?}",
        headless.startup_error
    );
    assert_eq!(headless.status_message, None);
    assert_eq!(
        headless.config_paths.moved_notice().as_deref(),
        Some(NOTICE)
    );

    // A window says in its status bar where the settings live now.
    let state = headless.with_moved_settings_notice();
    assert_eq!(state.app_config.diff.context_lines, 7);
    assert_eq!(state.theme_spec, "oceanic");
    assert_eq!(
        state
            .theme_registry
            .resolve("oceanic", true, None)
            .theme
            .label,
        "Oceanic Deep"
    );
    assert_eq!(state.status_message.as_deref(), Some(NOTICE));
    assert!(!new_file.exists(), "a start writes nothing");

    // A theme that could not be loaded is still said: first the problem, then the notice.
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

    // The one thing that takes its place: the shell's environment could not be read. Then an
    // `XDG_CONFIG_HOME` from the shell's startup files is missing, and the paths the notice
    // names may not be the ones a start with it would use.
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

    let mut rt = runtime(state, true);
    assert!(shows(&rt, NOTICE), "the status bar shows the notice");

    // Settings names the file a save writes.
    rt.update(|s, _| s.open_settings());
    rt.frame(1.0 / 60.0);
    assert!(shows(&rt, "~/.config/glintdiff/config.toml"));

    // The first save writes the new file, leaves the old one as it was, and says both.
    rt.update(|s, _| {
        s.settings.draft.ui.inspector_open = !s.settings.draft.ui.inspector_open;
        assert!(s.save_settings(true));
    });
    rt.frame(1.0 / 60.0);
    let saved_message = "Saved settings to ~/.config/glintdiff/config.toml. The old file \
                         ~/Library/Application Support/glintdiff/config.toml was left in place \
                         and is no longer read.";
    assert_eq!(rt.state.status_message.as_deref(), Some(saved_message));
    assert!(shows(&rt, saved_message));
    assert_eq!(std::fs::read_to_string(&old_file).unwrap(), old_text);
    let written = AppConfig::load_from(&new_file).unwrap();
    assert_eq!(written, rt.state.app_config);
    assert_eq!(written.diff.context_lines, 7, "what was read is what moves");
    assert_eq!(written.ui.theme, "oceanic");

    // A second save says only where it wrote.
    rt.update(|s, _| {
        s.open_settings();
        s.settings.draft.ui.inspector_open = !s.settings.draft.ui.inspector_open;
        assert!(s.save_settings(true));
    });
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Saved settings to ~/.config/glintdiff/config.toml")
    );
    assert_eq!(std::fs::read_to_string(&old_file).unwrap(), old_text);

    // The next start reads the new file and has nothing to say about it; the theme that is
    // still in the old directory is still found.
    let next = open();
    let next = next.with_moved_settings_notice();
    assert_eq!(next.app_config, rt.state.app_config);
    assert_eq!(next.status_message, None);
    assert_eq!(
        next.theme_registry
            .resolve("oceanic", true, None)
            .theme
            .label,
        "Oceanic Deep"
    );
}

#[cfg(unix)]
#[test]
fn a_save_that_cannot_write_the_new_settings_file_says_which_and_keeps_the_old_settings() {
    use glintdiff_core::config_paths::{ConfigPaths, PathEnv, Platform};

    let home = tempfile::tempdir().unwrap();
    let old_file = home
        .path()
        .join("Library/Application Support/glintdiff/config.toml");
    std::fs::create_dir_all(old_file.parent().unwrap()).unwrap();
    let old_text = "[diff]\ncontext_lines = 7\n";
    std::fs::write(&old_file, old_text).unwrap();
    // `~/.config` is a file: the new location cannot be created.
    std::fs::write(home.path().join(".config"), "in the way").unwrap();
    let paths = ConfigPaths::from_env(&PathEnv {
        platform: Platform::MacOs,
        home: Some(home.path().to_path_buf()),
        ..PathEnv::default()
    });

    let fx = create_fixture();
    let mut state = AppState::from_config_at(fx.config.clone(), &paths, false);
    state.open_settings();
    state.settings.draft.ui.inspector_open = !state.settings.draft.ui.inspector_open;
    assert!(!state.save_settings(true));
    let status = state.status_message.clone().unwrap();
    assert!(
        status.starts_with(
            "Failed to save settings: config error: cannot write \
             ~/.config/glintdiff/config.toml: "
        ),
        "{status}"
    );
    assert!(state.settings.open, "the dialog and its draft stay");
    assert_eq!(std::fs::read_to_string(&old_file).unwrap(), old_text);
    // The next start still runs with the old file.
    let next = AppState::from_config_at(fx.config.clone(), &paths, false);
    assert_eq!(next.app_config.diff.context_lines, 7);
}

#[test]
fn a_state_given_no_configuration_paths_reads_and_claims_none() {
    use glintdiff_core::config_paths::ConfigPaths;

    // What every other test in this file starts from.
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    assert_eq!(state.config_paths, ConfigPaths::default());
    assert_eq!(
        state.app_config,
        glintdiff_core::config::AppConfig::default()
    );
    assert_eq!(state.status_message, None);
    state.open_settings();
    state.settings.draft.ui.inspector_open = !state.settings.draft.ui.inspector_open;
    assert!(!state.save_settings(true), "there is nowhere to write");
    let status = state.status_message.clone().unwrap();
    assert!(status.contains("GLINTDIFF_CONFIG"), "{status}");
    let mut rt = runtime(state, true);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.elements()
            .into_iter()
            .any(|e| e.text.as_deref() == Some("no configuration folder (set GLINTDIFF_CONFIG)")),
        "Settings names no file it would not write"
    );
}

/// The window draws its first frame before the change list has arrived. The notice is in the
/// status bar of that frame, and none of the answers that follow (the list, the first file,
/// the line counts) takes it away.
#[cfg(unix)]
#[test]
fn the_moved_settings_notice_stays_while_the_first_answers_of_a_start_arrive() {
    use glintdiff_core::config_paths::{ConfigPaths, PathEnv, Platform};

    const NOTICE: &str = "Settings now live in ~/.config/glintdiff/config.toml; they are read \
                          from ~/Library/Application Support/glintdiff/config.toml until you \
                          save in Settings (the old file is kept).";

    let home = tempfile::tempdir().unwrap();
    let old_dir = home.path().join("Library/Application Support/glintdiff");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::write(old_dir.join("config.toml"), "[diff]\ncontext_lines = 7\n").unwrap();
    let paths = ConfigPaths::from_env(&PathEnv {
        platform: Platform::MacOs,
        home: Some(home.path().to_path_buf()),
        ..PathEnv::default()
    });

    // The state as `main` builds it for a window: nothing waited for, the notice set.
    let fx = create_fixture();
    let state = AppState::from_config_in_background_at(fx.config.clone(), &paths, false)
        .with_moved_settings_notice();
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    assert!(state.is_listing_changes());
    assert_eq!(
        state.app_config.diff.context_lines, 7,
        "the old file is read"
    );
    let shows_notice = |rt: &Runtime<AppState>| frame_texts(rt).iter().any(|t| t == NOTICE);
    let mut rt = window_runtime(state);
    rt.poll = None;
    rt.frame(0.0);
    let texts = frame_texts(&rt);
    assert!(texts.iter().any(|t| t == "Listing changes..."), "{texts:?}");
    assert!(shows_notice(&rt), "{texts:?}");

    // The change list arrives.
    rt.update(|s, _| assert!(s.apply_next_answer()));
    assert!(!rt.state.is_listing_changes());
    assert!(!rt.state.entries.is_empty());
    rt.frame(0.016);
    assert!(shows_notice(&rt), "{:?}", frame_texts(&rt));

    // The first file and the line counts arrive.
    rt.update(|s, _| s.settle());
    assert_eq!(focused_path(&rt.state), Some(PRICING));
    assert_eq!(rt.state.summary.pending_stats, 0);
    rt.frame(0.032);
    assert!(shows_notice(&rt), "{:?}", frame_texts(&rt));

    // Starting wrote nothing.
    assert!(!home.path().join(".config").exists());
}

#[test]
fn start_without_a_repository_says_how_to_open_one() {
    use crate::start_ui::{
        OPEN_REPOSITORY_COMMAND, START_OPEN_PULL_REQUEST_KEY, START_OPEN_REPOSITORY_KEY,
        START_PAGE_KEY,
    };

    let open = |repo_path: &Path| {
        AppState::from_config_with_app_config(
            GuiConfig {
                repo_path: repo_path.to_path_buf(),
                cli_base: None,
                target: DiffTarget::BranchAndWorkingTree,
                cli_theme: None,
                open_pr: None,
                view: WorkspaceView::Review,
            },
            glintdiff_core::config::AppConfig::default(),
            glintdiff_core::theme::ThemeRegistry::builtin(),
            false,
        )
    };
    let non_git = tempfile::tempdir().unwrap();

    // Started without `--repo` outside a repository, as from Finder: not an error, and the
    // window offers to open a repository or a pull request.
    let state = open(non_git.path()).without_repo_argument();
    assert!(state.no_repository);
    let rt = runtime(state, true);
    assert!(rt.find("top-toolbar").is_some());
    assert!(rt.find(START_PAGE_KEY).is_some());
    assert!(rt.find(START_OPEN_REPOSITORY_KEY).is_some());
    assert!(rt.find(START_OPEN_PULL_REQUEST_KEY).is_some());
    assert!(rt.find("startup-error").is_none());
    assert!(
        rt.find("btn-start-page").is_none(),
        "there is no repository to close yet"
    );
    assert!(rt.find("diff-pane").is_none());
    // The command line is still named, below what the window itself can do.
    assert_eq!(
        text_of_key(&rt, "no-repository-command"),
        OPEN_REPOSITORY_COMMAND
    );

    // A path named with `--repo` that is not a repository is a mistake to report, and the
    // page under the report opens another one all the same.
    let state = open(non_git.path());
    assert!(!state.no_repository);
    let rt = runtime(state, true);
    assert!(rt.find("startup-error").is_some());
    assert!(
        rt.find("btn-start-page").is_none(),
        "the start page itself has nothing to close"
    );
    assert!(rt.find(START_OPEN_REPOSITORY_KEY).is_some());

    // Inside a repository nothing changes.
    let fx = create_fixture();
    let state = open(&fx.config.repo_path).without_repo_argument();
    assert!(!state.no_repository && state.startup_error.is_none());
    let mut rt = runtime(state, true);
    assert!(rt.find("diff-pane").is_some());

    // The scene shows the same state from a loaded review.
    let (_, scene) = SCENES
        .iter()
        .find(|(name, _)| *name == crate::START_PAGE_SCENE)
        .expect("the start page scene");
    rt.update(|s, _| scene(s));
    rt.frame(1.0 / 60.0);
    assert!(rt.find(START_PAGE_KEY).is_some());
    assert!(rt.find("diff-pane").is_none());
}

#[test]
fn the_home_scene_shows_the_start_page_over_the_review() {
    use crate::start_ui::{START_BACK_KEY, START_PAGE_KEY};

    let fx = create_fixture();
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    let (_, scene) = SCENES
        .iter()
        .find(|(name, _)| *name == crate::HOME_SCENE)
        .expect("the home scene");
    rt.update(|s, _| scene(s));
    rt.frame(1.0 / 60.0);

    // The review stayed open behind the page, which offers the way back.
    assert!(rt.state.workspace.is_some() && rt.state.start_page_open);
    assert!(rt.find(START_PAGE_KEY).is_some());
    assert!(rt.find(START_BACK_KEY).is_some());
    assert!(rt.find("diff-pane").is_some());
    assert!(rt.find("start-page-layer").is_some());

    rt.update(|s, _| s.close_start_page());
    rt.frame(2.0 / 60.0);
    assert!(rt.find(START_PAGE_KEY).is_none());
    assert!(rt.find("diff-pane").is_some());
}

// ----- Issue 102: the start page, the File menu and switching repository ------------------

/// Settings and state under a scratch home directory, resolved as on Linux on whatever host
/// runs the test. Nothing of whoever runs the tests is read or written.
fn scratch_home_paths(home: &Path) -> glintdiff_core::config_paths::ConfigPaths {
    use glintdiff_core::config_paths::{ConfigPaths, PathEnv, Platform};
    ConfigPaths::from_env(&PathEnv {
        platform: Platform::Unix,
        home: Some(home.to_path_buf()),
        ..PathEnv::default()
    })
}

/// A repository at `parent/name`: `file` committed on `main` and changed on `branch`, with
/// `remote` as its `origin` when one is given.
fn scratch_repository(
    parent: &Path,
    name: &str,
    branch: &str,
    file: &str,
    remote: Option<&str>,
) -> std::path::PathBuf {
    let repo = parent.join(name);
    let path = repo.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-b", "main"]);
    std::fs::write(
        &path,
        "pub fn total(a: i64, b: i64) -> i64 {\n    a + b\n}\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);
    git(&["checkout", "-b", branch]);
    std::fs::write(
        &path,
        "pub fn total(a: i64, b: i64) -> i64 {\n    a.saturating_add(b)\n}\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "feat: saturate the total"]);
    if let Some(url) = remote {
        git(&["remote", "add", "origin", url]);
    }
    repo
}

fn repo_config(repo: &Path) -> GuiConfig {
    GuiConfig {
        repo_path: repo.to_path_buf(),
        cli_base: None,
        target: DiffTarget::BranchAndWorkingTree,
        cli_theme: None,
        open_pr: None,
        view: WorkspaceView::Review,
    }
}

/// A window started outside any repository that remembers what it opens, with its settings
/// and its list under `home`. It waits for its answers, as a headless state does.
fn start_page_app(home: &Path) -> AppState {
    let nowhere = home.join("not-a-repository");
    std::fs::create_dir_all(&nowhere).unwrap();
    let state = AppState::from_config_at(repo_config(&nowhere), &scratch_home_paths(home), false)
        .without_repo_argument()
        .with_recent_repositories();
    assert!(state.no_repository);
    state
}

/// A window on `repo` that remembers what it opens, with its settings and list under `home`.
fn window_app(home: &Path, repo: &Path) -> AppState {
    AppState::from_config_at(repo_config(repo), &scratch_home_paths(home), false)
        .with_recent_repositories()
}

fn polled_window(state: AppState) -> Runtime<AppState> {
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    rt
}

fn frames(rt: &mut Runtime<AppState>) {
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
}

/// The working tree of the open repository, through links.
fn open_repository_path(state: &AppState) -> Option<std::path::PathBuf> {
    let ws = state.workspace.as_ref()?;
    std::fs::canonicalize(ws.git.workdir()).ok()
}

fn canonical(path: &Path) -> std::path::PathBuf {
    std::fs::canonicalize(path).unwrap()
}

/// The recent list as it is in its file under `home`.
fn stored_recents(home: &Path) -> Vec<std::path::PathBuf> {
    let paths = scratch_home_paths(home);
    glintdiff_core::recent::RecentRepositories::load(paths.recent_file().unwrap()).paths()
}

const APP_FILE: &str = "src/app.rs";
const PLATFORM_FILE: &str = "lib/core.rs";

#[test]
fn the_start_page_opens_the_folder_the_picker_returns() {
    use crate::start_ui::{
        START_OPEN_PULL_REQUEST_KEY, START_OPEN_REPOSITORY_KEY, START_PAGE_KEY,
        START_RECENT_EMPTY_KEY,
    };

    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let mut rt = polled_window(start_page_app(home.path()));

    // The page: two actions with names for assistive technology, and no list yet.
    assert!(rt.find(START_PAGE_KEY).is_some());
    assert_eq!(
        accessible(&rt, START_PAGE_KEY).1,
        "Start page",
        "the page is a named group"
    );
    assert_eq!(
        accessible(&rt, START_OPEN_REPOSITORY_KEY),
        (
            "button".into(),
            "Open Repository…".into(),
            vec!["checked".into()]
        )
    );
    assert_eq!(
        accessible(&rt, START_OPEN_PULL_REQUEST_KEY),
        (
            "button".into(),
            "Open Pull Request…".into(),
            vec!["unchecked".into()]
        )
    );
    assert_eq!(
        text_of_key(&rt, START_RECENT_EMPTY_KEY),
        "Repositories you open are listed here."
    );
    assert!(stored_recents(home.path()).is_empty());

    // Open Repository shows the system's folder picker. Cancelling it changes nothing.
    click(&mut rt, START_OPEN_REPOSITORY_KEY);
    frames(&mut rt);
    let (kind, options) = rt.file_dialog().expect("the folder picker");
    assert_eq!(kind, rune::FileDialogKind::Folder);
    assert_eq!(options.title, "Open Repository");
    rt.resolve_file_dialog(None).unwrap();
    frames(&mut rt);
    assert!(rt.state.workspace.is_none());
    assert!(rt.find(START_PAGE_KEY).is_some());

    // A folder that is no repository is not opened, and the status bar says why.
    let plain_folder = repos.path().join("notes");
    std::fs::create_dir_all(&plain_folder).unwrap();
    window_key(&mut rt, Key::Text("o".into()), plain());
    rt.resolve_file_dialog(Some(plain_folder.clone())).unwrap();
    frames(&mut rt);
    assert!(rt.state.workspace.is_none());
    let status = rt.state.status_message.clone().unwrap();
    assert!(status.contains("is not a Git repository"), "{status}");
    assert!(stored_recents(home.path()).is_empty(), "nothing opened");

    // The repository's folder is: the window shows its review without a restart.
    window_key(&mut rt, Key::Enter, plain());
    rt.resolve_file_dialog(Some(app.clone())).unwrap();
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert!(!rt.state.no_repository && rt.state.startup_error.is_none());
    assert!(rt.find(START_PAGE_KEY).is_none());
    assert!(rt.find("diff-pane").is_some());
    assert_eq!(entry_paths(&rt.state), [APP_FILE]);
    assert_eq!(focused_path(&rt.state), Some(APP_FILE));
    assert!(
        frame_texts(&rt)
            .iter()
            .any(|t| t.starts_with("feature/proj-128-csv-export")),
        "{:?}",
        frame_texts(&rt)
    );
    // It is remembered once it has opened.
    assert_eq!(stored_recents(home.path()), std::slice::from_ref(&app));

    // A folder inside it is the same repository, which is open already.
    rt.update(|s, _| s.open_repository(app.join("src")));
    frames(&mut rt);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("example-app is already open.")
    );

    // A folder dropped on the window is opened the same way; a dropped file is not.
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-97-retry-webhooks",
        PLATFORM_FILE,
        None,
    );
    rt.drop_files(vec![app.join(APP_FILE)], Some((400.0, 300.0)));
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    rt.drop_files(vec![platform.clone()], Some((400.0, 300.0)));
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
    assert_eq!(entry_paths(&rt.state), [PLATFORM_FILE]);
    assert_eq!(stored_recents(home.path()), [platform, app]);
}

#[test]
fn another_repository_replaces_the_review_and_keeps_nothing_of_the_one_before() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-97-retry-webhooks",
        PLATFORM_FILE,
        None,
    );

    let mut state = window_app(home.path(), &app);
    let app_comment = store_file_comment(&state, APP_FILE, "Only in example-app");
    state.refresh_entries();
    state.toggle_focused_file_reviewed();
    assert_eq!(state.all_comments.len(), 1);
    assert_eq!(state.summary.reviewed_files, 1);
    // Things a reviewer leaves behind in a review.
    state.inspector_open = true;
    state.nav_width = 333.0;
    state.diff_layout = DiffLayoutMode::Unified;
    state.collapsed_dirs.insert("src".into());
    state.set_nav_scope(crate::NavScope::AllFiles);
    state.open_palette();
    let mut rt = polled_window(state);
    let stamp = rt.state.main_rows_stamp();

    rt.update(|s, _| s.open_repository(platform.clone()));
    frames(&mut rt);

    // The review on screen is the other repository's, whole and only.
    let s = &rt.state;
    assert_eq!(open_repository_path(s), Some(canonical(&platform)));
    assert_eq!(s.config.repo_path, platform);
    assert_eq!(entry_paths(s), [PLATFORM_FILE]);
    assert_eq!(s.selected_path.as_deref(), Some(PLATFORM_FILE));
    assert_eq!(focused_path(s), Some(PLATFORM_FILE));
    assert!(s.all_comments.is_empty());
    assert_eq!(s.summary.reviewed_files, 0);
    assert_eq!(s.summary.total_files, 1);
    assert!(s.collapsed_dirs.is_empty());
    assert_eq!(s.nav_scope, crate::NavScope::Changed);
    assert!(!s.palette_open && !s.composer_open && !s.publish_open);
    assert!(s.repo_files.iter().all(|f| f != APP_FILE));
    let texts = frame_texts(&rt);
    assert!(
        texts
            .iter()
            .any(|t| t.starts_with("feature/proj-97-retry-webhooks")),
        "{texts:?}"
    );
    assert!(texts.iter().all(|t| !t.contains("proj-128")), "{texts:?}");
    // How the window is laid out stays the reviewer's.
    assert!(s.inspector_open);
    assert_eq!(s.nav_width, 333.0);
    assert_eq!(s.diff_layout, DiffLayoutMode::Unified);
    // A row handler of the repository before is refused by its stamp.
    rt.update(|s, _| assert!(!s.main_rows_are(stamp)));

    // What is stored now goes to this repository's database, and the other one's is as it was.
    let platform_comment = store_file_comment(&rt.state, PLATFORM_FILE, "Only in platform");
    rt.update(|s, _| s.refresh_entries());
    assert_eq!(rt.state.all_comments.len(), 1);
    assert_eq!(rt.state.all_comments[0].body, "Only in platform");
    assert_eq!(app_comment, platform_comment, "ids are per database");

    rt.update(|s, _| s.open_repository(app.clone()));
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert_eq!(rt.state.all_comments.len(), 1);
    assert_eq!(rt.state.all_comments[0].body, "Only in example-app");
    assert_eq!(rt.state.summary.reviewed_files, 1);
    assert_eq!(stored_recents(home.path()), [app, platform]);
}

#[test]
fn a_late_answer_of_the_repository_before_changes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-97-retry-webhooks",
        PLATFORM_FILE,
        None,
    );

    // A window: nothing is waited for. A file of the first repository is on its way.
    let mut state = window_app(home.path(), &fx.config.repo_path).load_in_background();
    state.select_file("tests/pricing_test.rs");
    state.ensure_repo_files_loaded();
    assert!(state.outstanding_requests() > 0);

    state.open_repository(platform.clone());
    assert!(
        state.is_opening_repository(),
        "opening runs off the UI thread"
    );
    state.wait_for_repository_open();
    // The first frame of the other repository is the one a start has: nothing listed yet.
    assert_eq!(open_repository_path(&state), Some(canonical(&platform)));
    assert!(state.is_listing_changes());
    assert!(state.entries.is_empty());
    assert!(state.focused.is_none() && state.pending_load().is_none());
    assert_eq!(state.outstanding_requests(), 1, "only its own change list");

    // Everything that arrives from here on is the other repository's.
    state.settle();
    assert_eq!(entry_paths(&state), [PLATFORM_FILE]);
    assert_eq!(focused_path(&state), Some(PLATFORM_FILE));
    assert!(state.repo_files.iter().all(|f| !f.contains("pricing")));
    assert_eq!(state.summary.pending_stats, 0);
    assert!(!state.poll_worker(), "no answer is left over");
}

#[test]
fn unsaved_text_is_not_given_up_without_asking() {
    use crate::repository_ui::{SWITCH_DIALOG_KEY, SWITCH_DISCARD_KEY, SWITCH_KEEP_KEY};

    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-97-retry-webhooks",
        PLATFORM_FILE,
        None,
    );
    let mut rt = polled_window(window_app(home.path(), &app));

    // A comment is being written when another repository is asked for.
    rt.update(|s, _| {
        s.open_composer(None, None);
        s.composer_body = rune::TextEdit::new("Half a thought about");
    });
    frames(&mut rt);
    rt.update(|s, _| s.open_repository(platform.clone()));
    frames(&mut rt);
    assert!(rt.state.switch_awaits_answer());
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert_eq!(
        accessible(&rt, SWITCH_DIALOG_KEY).1,
        "Open another repository?"
    );
    assert!(
        frame_texts(&rt)
            .iter()
            .any(|t| t == "• The comment you are writing"),
        "{:?}",
        frame_texts(&rt)
    );
    assert!(rt.find(SWITCH_KEEP_KEY).is_some() && rt.find(SWITCH_DISCARD_KEY).is_some());
    // Nothing was opened for the question: the other repository has no review database.
    assert!(!platform.join(".git/glintdiff.db").exists());

    // While it is asked no other key acts on the review underneath.
    window_key(&mut rt, Key::Text("v".into()), plain());
    assert_eq!(rt.state.summary.reviewed_files, 0);
    // `Enter` is "Keep editing" until the other button is chosen: the draft is as it was,
    // and the keyboard is back in its field.
    window_key(&mut rt, Key::Enter, plain());
    assert!(!rt.state.switch_awaits_answer());
    assert!(rt.state.composer_open);
    assert_eq!(rt.state.composer_body.text, "Half a thought about");
    assert!(field_has_focus(&rt, crate::COMPOSER_INPUT_KEY));
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));

    // `Esc` keeps editing too, and so does the button.
    rt.update(|s, _| s.open_repository(platform.clone()));
    frames(&mut rt);
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.switch_awaits_answer() && rt.state.composer_open);
    rt.update(|s, _| s.close_repository());
    frames(&mut rt);
    assert_eq!(
        accessible(&rt, SWITCH_DIALOG_KEY).1,
        "Close the repository?"
    );
    click(&mut rt, SWITCH_KEEP_KEY);
    frames(&mut rt);
    assert!(!rt.state.switch_awaits_answer() && rt.state.composer_open);
    assert!(rt.state.workspace.is_some());

    // Every other kind of unsaved text is asked about the same way.
    rt.update(|s, _| {
        s.composer_open = false;
        s.composer_body = rune::TextEdit::default();
    });
    assert!(rt.state.unsaved_drafts().is_empty());
    rt.update(|s, _| s.assistant_input = rune::TextEdit::new("why is this"));
    assert_eq!(
        rt.state.unsaved_drafts(),
        ["The question to the assistant you have not sent"]
    );
    rt.update(|s, _| {
        s.assistant_input = rune::TextEdit::default();
        s.external.pull_request = Some(sample_pull_request());
        s.open_publish_modal();
        s.publish_summary = rune::TextEdit::new("Looks");
    });
    assert_eq!(
        rt.state.unsaved_drafts(),
        ["The review summary you are writing"]
    );
    rt.update(|s, _| {
        s.publish_open = false;
        s.publish_summary = rune::TextEdit::default();
        s.open_settings();
        s.settings.draft.diff.context_lines += 2;
    });
    assert_eq!(
        rt.state.unsaved_drafts(),
        ["The settings you changed and have not saved"]
    );
    rt.update(|s, _| {
        s.cancel_settings();
        s.patterns_ui.form.draft.prefix = "PROJ-".into();
    });
    assert_eq!(
        rt.state.unsaved_drafts(),
        ["The issue tracker pattern you are adding"]
    );
    rt.update(|s, _| s.patterns_ui.form.draft = Default::default());

    // "Discard and open" goes on: `Tab` chooses it and `Enter` presses it.
    rt.update(|s, _| {
        s.open_composer(None, None);
        s.composer_body = rune::TextEdit::new("Never mind");
    });
    frames(&mut rt);
    rt.update(|s, _| s.open_repository(platform.clone()));
    frames(&mut rt);
    window_key(&mut rt, Key::Tab, plain());
    window_key(&mut rt, Key::Enter, plain());
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
    assert!(!rt.state.composer_open && rt.state.composer_body.text.is_empty());
    assert!(rt.find(SWITCH_DIALOG_KEY).is_none());
    // The draft was given up, not saved somewhere.
    let reopened =
        glintdiff_core::ReviewWorkspace::open(&app, None, DiffTarget::BranchAndWorkingTree)
            .unwrap();
    assert!(
        reopened
            .store
            .list_comments(reopened.session.id, None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn the_title_bar_toggles_the_start_page_over_the_review() {
    use crate::panel_toggle::SidePanel;
    use crate::repository_ui::{SWITCH_DIALOG_KEY, SWITCH_DISCARD_KEY};
    use crate::start_ui::{START_BACK_KEY, START_PAGE_KEY, recent_row_key};

    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-97-retry-webhooks",
        PLATFORM_FILE,
        None,
    );
    let mut rt = polled_window(window_app(home.path(), &app));

    // A named button in the title bar, left of the brand and the review's controls.
    assert_eq!(
        accessible(&rt, "btn-start-page"),
        ("button".into(), "Home".into(), vec!["unchecked".into()])
    );
    assert_eq!(
        help_of_key(&rt, "btn-start-page").as_deref(),
        Some("Show the start page")
    );
    let [home_x, _, home_w, _] = rect_of_key(&rt, "btn-start-page");
    let [brand_x, _, _, _] = rect_of_key(&rt, "brand-badge");
    assert!(home_x + home_w <= brand_x);

    // Close Repository in the palette is still reachable by the page's other names.
    let palette_has_close = |rt: &mut Runtime<AppState>, query: &str| {
        rt.state.palette_query = rune::TextEdit::new(query);
        rt.state
            .filtered_palette_entries()
            .iter()
            .any(|entry| matches!(entry.action, crate::PaletteAction::CloseRepository))
    };
    for query in ["start", "home", "close repository"] {
        assert!(palette_has_close(&mut rt, query), "{query}");
    }
    let palette_has_show = |rt: &mut Runtime<AppState>, query: &str| {
        rt.state.palette_query = rune::TextEdit::new(query);
        rt.state
            .filtered_palette_entries()
            .iter()
            .any(|entry| matches!(entry.action, crate::PaletteAction::ShowStartPage))
    };
    assert!(palette_has_show(&mut rt, "home"));
    assert!(palette_has_show(&mut rt, "start"));
    rt.state.palette_query = rune::TextEdit::default();

    // The palette opens the page too, and the Home button closes it.
    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::ShowStartPage));
    frames(&mut rt);
    assert!(rt.state.start_page_open && rt.find(START_PAGE_KEY).is_some());
    click(&mut rt, "btn-start-page");
    frames(&mut rt);
    assert!(!rt.state.start_page_open);

    // The page goes over the review without closing it: the worker, the drafts and the
    // reading position are all still there.
    let paths = entry_paths(&rt.state);
    rt.update(|s, _| s.assistant_input = rune::TextEdit::new("Why is this?"));
    click(&mut rt, "btn-start-page");
    frames(&mut rt);
    assert!(rt.state.start_page_open);
    assert!(rt.state.workspace.is_some());
    assert!(rt.state.shows_start_page());
    assert!(rt.find(START_PAGE_KEY).is_some());
    // The review stays mounted under the opaque page, so its panes keep their scroll state.
    assert!(
        rt.find("diff-pane").is_some(),
        "the review is still mounted"
    );
    let layer = rect_of_key(&rt, "start-page-layer");
    let diff = rect_of_key(&rt, "diff-pane");
    assert!(
        layer[0] <= diff[0]
            && layer[1] <= diff[1]
            && layer[0] + layer[2] >= diff[0] + diff[2]
            && layer[1] + layer[3] >= diff[1] + diff[3],
        "the page covers the review: {layer:?} vs {diff:?}"
    );

    // Nothing under the page takes a click, a wheel step, a right click, Tab or `⌘A`.
    let cursor = rt.state.active_diff_cursor;
    let offset = rt.state.preview.text_scroll_offset();
    // A point over the diff in the page's margin, beside the column of its rows and cards:
    // the page takes the click, and nothing of it is pressed.
    let [left, top, width, height] = rect_of_key(&rt, "diff-scroll");
    let (x, y) = (left + width - 8.0, top + height / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.wheel(x, y, -90.0);
    rt.frame(1.0 / 60.0);
    secondary_click_at(&mut rt, (x, y));
    rt.frame(1.0 / 60.0);
    window_key(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.active_diff_cursor, cursor);
    assert_eq!(rt.state.preview.text_scroll_offset(), offset);
    assert!(
        rt.popup_menu().is_none(),
        "the code menu opened under the page"
    );
    assert!(
        rt.elements()
            .into_iter()
            .any(|e| e.focused && !e.exiting && e.path.contains(START_PAGE_KEY)),
        "Tab left the start page"
    );
    window_key(&mut rt, Key::Command('a'), cmd());
    assert_eq!(rt.selected_text(), None, "⌘A selected the covered diff");
    assert_eq!(rt.state.assistant_input.text, "Why is this?");
    assert_eq!(entry_paths(&rt.state), paths);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));

    // The button stays put and shows that the page is over the review; the panel toggles
    // are disabled there, as on the page without a repository.
    assert_eq!(
        accessible(&rt, "btn-start-page"),
        ("button".into(), "Home".into(), vec!["checked".into()])
    );
    assert_eq!(
        help_of_key(&rt, "btn-start-page").as_deref(),
        Some("Back to the review")
    );
    for panel in [SidePanel::Navigator, SidePanel::Inspector] {
        assert_eq!(
            accessible(&rt, panel.toggle_key()).2,
            ["disabled", "unchecked"],
            "{panel:?} is enabled over the start page"
        );
    }

    // The page offers a way back, with the key that does the same.
    assert_eq!(accessible(&rt, START_BACK_KEY).1, "Back to review");
    assert_eq!(
        help_of_key(&rt, START_BACK_KEY).as_deref(),
        Some("Back to the review (Esc)")
    );

    // A second press on Home returns to the review as it was.
    click(&mut rt, "btn-start-page");
    frames(&mut rt);
    assert!(!rt.state.start_page_open && !rt.state.shows_start_page());
    assert!(rt.find("diff-pane").is_some() && rt.find(START_PAGE_KEY).is_none());
    assert_eq!(rt.state.assistant_input.text, "Why is this?");
    assert_eq!(entry_paths(&rt.state), paths);
    assert_eq!(
        accessible(&rt, SidePanel::Navigator.toggle_key()).2,
        ["checked"],
        "the panels work again once the page is gone"
    );

    // So do the page's back button and Esc.
    click(&mut rt, "btn-start-page");
    frames(&mut rt);
    click(&mut rt, START_BACK_KEY);
    frames(&mut rt);
    assert!(!rt.state.start_page_open && rt.find("diff-pane").is_some());

    click(&mut rt, "btn-start-page");
    frames(&mut rt);
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.start_page_open && rt.find("diff-pane").is_some());

    // A palette command that works on the review takes the page away first.
    click(&mut rt, "btn-start-page");
    frames(&mut rt);
    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::SelectFile(APP_FILE.into())));
    frames(&mut rt);
    assert!(!rt.state.start_page_open && rt.find("diff-pane").is_some());

    // The already-open repository in Recent is a way back too, not a reload.
    click(&mut rt, "btn-start-page");
    frames(&mut rt);
    click(&mut rt, &recent_row_key(0));
    frames(&mut rt);
    assert!(!rt.state.start_page_open);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert_eq!(entry_paths(&rt.state), paths);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("example-app is already open.")
    );

    // Choosing another repository from the page still asks about what would be lost.
    click(&mut rt, "btn-start-page");
    frames(&mut rt);
    rt.update(|s, _| s.open_recent(&platform));
    frames(&mut rt);
    assert!(rt.state.switch_awaits_answer());
    assert_eq!(
        accessible(&rt, SWITCH_DIALOG_KEY).1,
        "Open another repository?"
    );
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert!(rt.state.start_page_open);

    // Discarding switches the review and leaves the page.
    click(&mut rt, SWITCH_DISCARD_KEY);
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
    assert!(!rt.state.start_page_open && rt.find("diff-pane").is_some());
    assert!(rt.state.assistant_input.text.is_empty());
}

#[test]
fn a_home_round_trip_keeps_the_scroll_where_it_was() {
    use crate::preview::DIFF_SCROLL_KEY;
    use crate::start_ui::{START_BACK_KEY, START_PAGE_KEY};

    let home = tempfile::tempdir().unwrap();
    let fx = create_long_diff_fixture();
    let mut rt = polled_window(window_app(home.path(), &fx.config.repo_path));

    let (x, y) = rt.find(DIFF_SCROLL_KEY).expect("the diff pane");
    for _ in 0..12 {
        rt.wheel(x, y, -90.0);
        rt.frame(1.0 / 60.0);
    }
    let offset = rt.state.preview.text_scroll_offset();
    assert!(offset > 900.0, "the diff did not scroll: {offset}");

    // The page goes over the mounted review, so no viewport can fall back to its start.
    for way in 0..3 {
        click(&mut rt, "btn-start-page");
        frames(&mut rt);
        assert!(rt.find(START_PAGE_KEY).is_some());
        assert_eq!(rt.state.preview.text_scroll_offset(), offset, "way {way}");
        match way {
            0 => click(&mut rt, "btn-start-page"),
            1 => click(&mut rt, START_BACK_KEY),
            _ => {
                window_key(&mut rt, Key::Escape, plain());
            }
        }
        frames(&mut rt);
        assert!(!rt.state.start_page_open, "way {way}");
        assert_eq!(rt.state.preview.text_scroll_offset(), offset, "way {way}");
    }
}

#[test]
fn a_home_round_trip_keeps_the_keyboard_in_its_pane() {
    use crate::focus_ui::NAV_PANE_KEY;
    use glintdiff_core::focus::FocusPane;

    let fx = create_fixture();
    let mut rt = polled_window(AppState::from_config(fx.config.clone(), false));
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    frames(&mut rt);
    let focused_key = |rt: &Runtime<AppState>| {
        rt.elements()
            .into_iter()
            .find(|e| e.focused && !e.exiting)
            .and_then(|e| e.key)
    };
    assert_eq!(focused_key(&rt).as_deref(), Some(NAV_PANE_KEY));

    click(&mut rt, "btn-start-page");
    frames(&mut rt);
    assert!(rt.state.start_page_open);
    window_key(&mut rt, Key::Escape, plain());
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    assert_eq!(
        focused_key(&rt).as_deref(),
        Some(NAV_PANE_KEY),
        "the keyboard stayed in the navigator"
    );
}

#[test]
fn the_review_progress_is_not_cut_with_a_pull_request_and_an_issue() {
    use glintdiff_core::references::PrimaryIssue;

    let repos = tempfile::tempdir().unwrap();
    let repo = scratch_repository(
        repos.path(),
        "example-app",
        "proj-142-totals",
        APP_FILE,
        None,
    );
    let mut state = AppState::from_config(repo_config(&repo), false);
    let mut pull_request = sample_pull_request();
    pull_request.number = 128;
    pull_request.url = "https://github.com/acme/platform/pull/128".into();
    state.external.pull_request = Some(pull_request);
    state.external.primary_issue = Some(PrimaryIssue {
        key: "PROJ-142".into(),
        url: Some("https://example.test/browse/PROJ-142".into()),
        pinned: false,
        sources: Vec::new(),
    });
    // The counts and names the documentation screenshot shows at 1320 pt.
    state.summary.total_files = 9;
    state.summary.reviewed_files = 1;
    state.summary.stale_files = 1;
    state.summary.open_comments = 3;

    let mut rt = runtime(state, true);
    // The macOS traffic lights take their room at the left end, as in the screenshot.
    rt.set_titlebar_inset(78.0);
    rt.frame(1.0);
    let progress = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("toolbar-progress-text"))
        .expect("the progress text");
    let text = progress.text.expect("progress text");
    assert_eq!(text, "1/9 reviewed · 1 stale · 3 notes");
    assert!(!progress.text_cut, "the progress text was cut: {text}");
}

#[test]
fn no_repository_is_opened_while_a_review_is_being_published() {
    let repos = tempfile::tempdir().unwrap();
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-97-retry-webhooks",
        PLATFORM_FILE,
        None,
    );
    let fx = create_fixture();
    let mut state = background_state(&fx);
    state.external.pull_request = Some(sample_pull_request());
    state.open_publish_modal();
    state.publish_summary = rune::TextEdit::new("Looks good.");
    state.submit_publish_review();
    assert!(state.is_publishing());

    state.open_repository(platform.clone());
    assert_eq!(
        open_repository_path(&state),
        Some(canonical(&fx.config.repo_path))
    );
    assert_eq!(
        state.status_message.as_deref(),
        Some(
            "A review is being published to the pull request. Wait until this line says it \
             was published, then open the repository."
        )
    );
    state.close_repository();
    assert!(state.workspace.is_some());
    assert!(
        state
            .status_message
            .as_deref()
            .unwrap()
            .ends_with("then close the repository.")
    );

    // Once the outcome is in, it opens.
    state.settle();
    assert!(!state.is_publishing());
    state.open_repository(platform.clone());
    state.wait_for_repository_open();
    assert_eq!(open_repository_path(&state), Some(canonical(&platform)));
}

#[test]
fn a_click_meant_for_the_repository_before_stores_nothing_in_the_new_one() {
    use glintdiff_core::store::CommentState;

    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-97-retry-webhooks",
        PLATFORM_FILE,
        None,
    );
    // Both reviews have a comment, and a database numbers its comments from one: the same id.
    let platform_comment = {
        let state = window_app(home.path(), &platform);
        store_file_comment(&state, PLATFORM_FILE, "Open in platform")
    };
    let state = window_app(home.path(), &app);
    let app_comment = store_file_comment(&state, APP_FILE, "Open in example-app");
    assert_eq!(app_comment, platform_comment);
    let mut rt = polled_window(state);
    let comment_state = |s: &AppState| {
        let ws = s.workspace.as_ref().unwrap();
        ws.store.list_comments(ws.session.id, None).unwrap()[0].state
    };

    // The switch and a click on a row the frame before drew arrive in one batch of input:
    // the click names a comment of the repository that was left.
    rt.update(|s, _| {
        s.open_repository(platform.clone());
        s.resolve_comment(app_comment);
        s.accept_proposal(1);
        s.dismiss_proposal(1);
        s.set_issue_pin(glintdiff_core::references::IssuePin::Cleared);
        s.reply_to_published(app_comment);
    });
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
    assert!(rt.state.thread_dialog.is_none());
    assert_eq!(comment_state(&rt.state), CommentState::Open);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Another repository was opened. Try again.")
    );

    // Once a frame has shown the new repository, its rows act on it.
    frames(&mut rt);
    rt.update(|s, _| s.resolve_comment(platform_comment));
    assert_eq!(comment_state(&rt.state), CommentState::Resolved);
}

#[test]
fn recent_repositories_persist_show_their_review_and_can_be_removed() {
    use crate::start_ui::{START_RECENT_EMPTY_KEY, StartRow, recent_remove_key, recent_row_key};

    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-97-retry-webhooks",
        PLATFORM_FILE,
        None,
    );
    // Opened by another window and never reviewed: it is listed, and has no database.
    let untouched = scratch_repository(repos.path(), "docs-site", "main-2", "index.md", None);
    let list_file = scratch_home_paths(home.path())
        .recent_file()
        .unwrap()
        .to_path_buf();
    glintdiff_core::recent::RecentRepositories::record(&list_file, &untouched, chrono::Utc::now())
        .unwrap();

    // One session: a file of example-app is marked, then platform is opened, then closed.
    let mut rt = polled_window(start_page_app(home.path()));
    rt.update(|s, _| s.open_repository(app.clone()));
    frames(&mut rt);
    rt.update(|s, _| s.toggle_focused_file_reviewed());
    rt.update(|s, _| s.open_repository(platform.clone()));
    frames(&mut rt);
    rt.update(|s, _| s.close_repository());
    frames(&mut rt);
    assert!(rt.state.workspace.is_none() && rt.state.no_repository);
    assert_eq!(rt.state.status_message.as_deref(), Some("Closed platform."));
    assert_eq!(
        stored_recents(home.path()),
        [platform.clone(), app.clone(), untouched.clone()]
    );
    drop(rt);

    // The next start lists them, the most recent first, each with its branch and what its
    // review database holds.
    let mut rt = polled_window(start_page_app(home.path()));
    let texts = frame_texts(&rt);
    for shown in [
        "platform",
        "feature/proj-97-retry-webhooks",
        "example-app",
        "feature/proj-128-csv-export",
        "1 file marked reviewed",
        "docs-site",
        "main-2",
    ] {
        assert!(texts.iter().any(|t| t == shown), "{shown}: {texts:?}");
    }
    assert!(rt.find(START_RECENT_EMPTY_KEY).is_none());
    assert_eq!(
        accessible(&rt, &recent_row_key(1)).0,
        "button",
        "a row is a button"
    );
    assert!(
        accessible(&rt, &recent_row_key(1))
            .1
            .starts_with("Open example-app, "),
        "{:?}",
        accessible(&rt, &recent_row_key(1))
    );
    // Looking at a repository created nothing in it.
    assert!(!untouched.join(".git/glintdiff.db").exists());
    assert!(!untouched.join(".git/glintdiff.db-wal").exists());

    // The keyboard: the cursor starts on Open Repository and walks down the list; Enter
    // opens the repository it is on.
    assert_eq!(rt.state.start_cursor(), StartRow::OpenRepository);
    window_key(&mut rt, Key::Text("j".into()), plain());
    window_key(&mut rt, Key::Down, plain());
    window_key(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.start_cursor(), StartRow::Recent(1));
    window_key(&mut rt, Key::Enter, plain());
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert_eq!(rt.state.summary.reviewed_files, 1);
    assert_eq!(
        stored_recents(home.path()),
        [app.clone(), platform.clone(), untouched.clone()]
    );
    drop(rt);

    // A repository whose folder is gone is shown as missing. It does not open, and it can be
    // taken out of the list with the key or its button.
    std::fs::remove_dir_all(&platform).unwrap();
    std::fs::remove_dir_all(untouched.join(".git")).unwrap();
    let mut rt = polled_window(start_page_app(home.path()));
    let texts = frame_texts(&rt);
    assert!(
        texts
            .iter()
            .any(|t| t == "Missing: the folder is not there any more"),
        "{texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t == "Missing: the folder is no Git repository any more"),
        "{texts:?}"
    );
    click(&mut rt, &recent_row_key(1));
    frames(&mut rt);
    assert!(rt.state.workspace.is_none());
    let status = rt.state.status_message.clone().unwrap();
    assert!(
        status.ends_with(
            "Missing: the folder is not there any more. Remove it from the list with x."
        ),
        "{status}"
    );
    rt.update(|s, _| s.set_start_cursor(StartRow::Recent(1)));
    window_key(&mut rt, Key::Text("x".into()), plain());
    assert_eq!(
        stored_recents(home.path()),
        [app.clone(), untouched.clone()]
    );
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Removed platform from the recent repositories.")
    );
    click(&mut rt, &recent_remove_key(1));
    frames(&mut rt);
    assert_eq!(stored_recents(home.path()), std::slice::from_ref(&app));

    // Clear forgets the rest: the file is gone.
    click(&mut rt, "start-recent-clear");
    frames(&mut rt);
    assert!(rt.state.recent_repositories().is_empty());
    assert!(!list_file.exists());
    assert_eq!(
        text_of_key(&rt, START_RECENT_EMPTY_KEY),
        "Repositories you open are listed here."
    );
}

#[test]
fn remembering_repositories_can_be_turned_off() {
    use crate::start_ui::START_RECENT_EMPTY_KEY;

    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let paths = scratch_home_paths(home.path());
    let list_file = paths.recent_file().unwrap().to_path_buf();

    let mut rt = polled_window(window_app(home.path(), &app));
    assert_eq!(stored_recents(home.path()), std::slice::from_ref(&app));

    // Saved turned off, the list is deleted and nothing is recorded from then on.
    rt.update(|s, _| {
        s.open_settings();
        s.settings.draft.ui.remember_recent_repositories = false;
        assert!(s.save_settings(true));
    });
    frames(&mut rt);
    assert!(!list_file.exists());
    assert!(rt.state.recent_repositories().is_empty());
    assert!(!rt.state.file_menu().has_recent());
    rt.update(|s, _| s.close_repository());
    frames(&mut rt);
    assert_eq!(
        text_of_key(&rt, START_RECENT_EMPTY_KEY),
        "Recent repositories are turned off in Settings."
    );
    rt.update(|s, _| s.open_repository(app.clone()));
    frames(&mut rt);
    assert!(rt.state.workspace.is_some());
    assert!(!list_file.exists());
    drop(rt);

    // A start with the setting off reads nothing and deletes any leftover list file.
    glintdiff_core::recent::RecentRepositories::record(&list_file, &app, chrono::Utc::now())
        .unwrap();
    let state = start_page_app(home.path());
    assert!(!state.app_config.ui.remember_recent_repositories);
    assert!(state.recent_repositories().is_empty());
    assert!(!list_file.exists());

    // Turned on again, the repository that is open is the first to be remembered.
    let mut state = window_app(home.path(), &app);
    assert!(!list_file.exists());
    state.open_settings();
    state.settings.draft.ui.remember_recent_repositories = true;
    assert!(state.save_settings(true));
    assert_eq!(stored_recents(home.path()), [app]);

    // A state that was not asked to keep a list (a headless render) keeps none.
    let quiet_home = tempfile::tempdir().unwrap();
    let fx = create_fixture();
    let state = AppState::from_config_at(
        fx.config.clone(),
        &scratch_home_paths(quiet_home.path()),
        false,
    );
    assert!(state.workspace.is_some());
    assert!(!state.remembers_repositories());
    assert!(
        !scratch_home_paths(quiet_home.path())
            .recent_file()
            .unwrap()
            .exists()
    );
}

#[test]
fn the_file_menu_and_the_palette_offer_what_can_act() {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::PaletteAction;
    use crate::repository_ui::{FileMenu, menu_items};

    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        None,
    );
    let labels = |s: &AppState| -> Vec<String> {
        s.filtered_palette_entries()
            .into_iter()
            .map(|e| e.label)
            .collect()
    };

    // The start page: nothing to close, nothing recent.
    let mut state = start_page_app(home.path());
    let sets = Rc::new(Cell::new(0usize));
    let counted = Rc::clone(&sets);
    state.set_menu_hook(Box::new(move |items| {
        // About, Open Repository, Open Pull Request, Open Recent, a separator, Close.
        assert_eq!(items.len(), 6);
        counted.set(counted.get() + 1);
    }));
    let mut rt = polled_window(state);
    assert_eq!(rt.state.file_menu(), FileMenu::default());
    assert_eq!(sets.get(), 1, "the menu bar is set once, not every frame");
    let palette = labels(&rt.state);
    assert!(palette.iter().any(|l| l == "Open Repository…"));
    assert!(palette.iter().any(|l| l.starts_with("Open Pull Request…")));
    assert!(palette.iter().all(|l| l != "Close Repository"));
    assert!(palette.iter().all(|l| l != "Clear Recent Repositories"));

    // Open Repository from the palette and from its keys is the folder picker.
    rt.update(|s, _| s.execute_palette_action(PaletteAction::OpenRepository));
    frames(&mut rt);
    assert!(rt.file_dialog().is_some());
    rt.resolve_file_dialog(None).unwrap();
    frames(&mut rt);
    let command_o = Mods {
        cmd: true,
        logo: true,
        ..Mods::default()
    };
    window_key(&mut rt, Key::Command('o'), command_o);
    assert!(rt.file_dialog().is_some(), "⌘O on macOS");
    rt.resolve_file_dialog(None).unwrap();
    frames(&mut rt);
    let ctrl_shift_o = Mods {
        cmd: true,
        ctrl: true,
        shift: true,
        ..Mods::default()
    };
    window_key(&mut rt, Key::Command('o'), ctrl_shift_o);
    assert!(rt.file_dialog().is_some(), "Ctrl+Shift+O elsewhere");
    rt.resolve_file_dialog(Some(app.clone())).unwrap();
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));

    // With a repository open: it can be closed, and it is the first recent one.
    let menu = rt.state.file_menu();
    assert!(menu.can_close && menu.has_recent());
    assert_eq!(menu.recent.len(), 1);
    assert_eq!(menu.recent[0].0, app);
    assert_eq!(sets.get(), 2);
    assert_eq!(menu_items(&menu).len(), 6);
    let palette = labels(&rt.state);
    for wanted in [
        "Open Repository…",
        "Close Repository",
        "Clear Recent Repositories",
        "Open Recent: example-app",
    ] {
        assert!(palette.iter().any(|l| l == wanted), "{wanted}: {palette:?}");
    }
    // `Ctrl+O` alone is still "jump back", and opens no picker.
    let ctrl_o = Mods {
        cmd: true,
        ctrl: true,
        ..Mods::default()
    };
    window_key(&mut rt, Key::Command('o'), ctrl_o);
    assert!(rt.file_dialog().is_none());

    // Close Repository goes back to the start page; Clear Recent empties the submenu.
    rt.update(|s, _| s.execute_palette_action(PaletteAction::CloseRepository));
    frames(&mut rt);
    assert!(rt.find(crate::start_ui::START_PAGE_KEY).is_some());
    assert!(!rt.state.file_menu().can_close);
    rt.update(|s, _| s.execute_palette_action(PaletteAction::OpenRecent(app.clone())));
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    rt.update(|s, _| s.execute_palette_action(PaletteAction::ClearRecent));
    frames(&mut rt);
    assert!(!rt.state.file_menu().has_recent());
    assert!(stored_recents(home.path()).is_empty());
}

thread_local! {
    /// The pull requests the offline starter was asked to open, and where.
    static OPENINGS: std::cell::RefCell<Vec<(std::path::PathBuf, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Stands in for the lookup at the host and the fetch: it records what was asked and answers
/// that it is offline, without a request.
fn offline_opening(
    repo: &Path,
    reference: glintdiff_core::pull_request::PullRequestRef,
    _: &glintdiff_core::config::AppConfig,
) -> glintdiff_core::pull_request::PullRequestOpening {
    OPENINGS.with(|o| {
        o.borrow_mut()
            .push((repo.to_path_buf(), reference.to_string()))
    });
    glintdiff_core::pull_request::PullRequestOpening::run(reference, |_| {
        Err(glintdiff_core::error::CoreError::PullRequest(
            "offline in this test".to_string(),
        ))
    })
}

fn openings() -> Vec<(std::path::PathBuf, String)> {
    OPENINGS.with(|o| o.borrow().clone())
}

/// Types `reference` into the "Open pull request" prompt and presses Enter.
fn submit_pull_request(rt: &mut Runtime<AppState>, reference: &str) {
    rt.update(|s, _| {
        if !s.open_pr.open {
            s.open_pull_request_prompt();
        }
        s.open_pr.input = rune::TextEdit::new(reference);
        s.submit_open_pull_request();
    });
    frames(rt);
}

/// Lets the offline starter's answer arrive.
fn await_opening(rt: &mut Runtime<AppState>) {
    let started = std::time::Instant::now();
    while rt.state.open_pr.fetching.is_some() {
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
        std::thread::sleep(std::time::Duration::from_millis(5));
        rt.frame(1.0 / 60.0);
    }
}

#[test]
fn a_pull_request_url_opens_in_the_known_repository_it_belongs_to() {
    use crate::pull_request_ui::{OPEN_PR_CHOOSE_FOLDER_KEY, OPEN_PR_REPOSITORIES_KEY};

    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        Some("git@github.com:acme/example-app.git"),
    );
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-97-retry-webhooks",
        PLATFORM_FILE,
        Some("https://github.com/acme/platform.git"),
    );
    // A second clone of the same repository, opened longer ago.
    let older_clone = scratch_repository(
        repos.path(),
        "platform-old",
        "feature/proj-12-first",
        PLATFORM_FILE,
        Some("git@github.com:acme/platform.git"),
    );
    let list_file = scratch_home_paths(home.path())
        .recent_file()
        .unwrap()
        .to_path_buf();
    for (minutes_ago, repo) in [(30, &older_clone), (20, &app), (10, &platform)] {
        glintdiff_core::recent::RecentRepositories::record(
            &list_file,
            repo,
            chrono::Utc::now() - chrono::Duration::minutes(minutes_ago),
        )
        .unwrap();
    }

    let mut state = start_page_app(home.path());
    state.open_pr.starter = offline_opening;
    let mut rt = polled_window(state);

    // Without a repository the prompt lists the ones a number can be opened in.
    window_key(&mut rt, Key::Text("#".into()), plain());
    assert!(rt.state.open_pr.open);
    assert!(rt.find(OPEN_PR_REPOSITORIES_KEY).is_some());
    assert!(
        accessible(&rt, "open-pr-repository-0")
            .1
            .starts_with("Open the number in platform, "),
        "{:?}",
        accessible(&rt, "open-pr-repository-0")
    );

    // A URL names its repository: the most recent clone that has it as a remote is opened,
    // the fetch starts there, and the status bar says which repository that was.
    submit_pull_request(&mut rt, "https://github.com/acme/platform/pull/12");
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
    assert_eq!(
        openings(),
        [(
            platform.clone(),
            "https://github.com/acme/platform/pull/12".to_string()
        )]
    );
    let opened_in = format!(
        "platform ({})",
        scratch_home_paths(home.path()).display(&platform)
    );
    assert_eq!(
        rt.state.status_message.clone().unwrap(),
        format!("Opened {opened_in} for pull request https://github.com/acme/platform/pull/12.")
    );
    await_opening(&mut rt);
    assert!(
        text_of_key(&rt, "open-pr-error").contains("offline in this test"),
        "{}",
        text_of_key(&rt, "open-pr-error")
    );

    // From the open repository, `owner/repo#N` of another known one switches to it.
    submit_pull_request(&mut rt, "acme/example-app#128");
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert_eq!(openings()[1], (app.clone(), "acme/example-app#128".into()));
    await_opening(&mut rt);
    // One that names the open repository is fetched where it is, and so is a number.
    submit_pull_request(&mut rt, "acme/example-app#129");
    await_opening(&mut rt);
    submit_pull_request(&mut rt, "7");
    await_opening(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert_eq!(
        openings()[2..],
        [
            (app.clone(), "acme/example-app#129".to_string()),
            (app.clone(), "#7".to_string())
        ]
    );

    // A repository no known clone has: the prompt says what is needed, fetches nothing, and
    // offers the folder picker for its clone.
    submit_pull_request(&mut rt, "https://github.com/acme/unknown/pull/3");
    assert_eq!(openings().len(), 4);
    assert_eq!(
        text_of_key(&rt, "open-pr-error"),
        "Pull request https://github.com/acme/unknown/pull/3 belongs to github.com/acme/unknown. \
         None of the repositories opened before has it as a Git remote: open a clone of \
         github.com/acme/unknown first (clone it if you have none), then open the pull request \
         again."
    );
    assert_eq!(
        accessible(&rt, OPEN_PR_CHOOSE_FOLDER_KEY).1,
        "Choose the folder of its clone"
    );
    click(&mut rt, OPEN_PR_CHOOSE_FOLDER_KEY);
    frames(&mut rt);
    assert!(rt.file_dialog().is_some());
    rt.resolve_file_dialog(Some(older_clone.clone())).unwrap();
    frames(&mut rt);
    assert_eq!(
        open_repository_path(&rt.state),
        Some(canonical(&older_clone))
    );
    assert_eq!(
        openings()[4],
        (
            older_clone.clone(),
            "https://github.com/acme/unknown/pull/3".to_string()
        )
    );
    await_opening(&mut rt);

    // Back on the start page, a number is opened in the repository chosen with the arrows.
    rt.update(|s, _| {
        s.close_open_pull_request();
        s.close_repository();
    });
    frames(&mut rt);
    assert!(rt.state.workspace.is_none());
    window_key(&mut rt, Key::Text("#".into()), plain());
    assert!(field_has_focus(&rt, crate::OPEN_PR_INPUT_KEY));
    // The list now starts with the clone that was just closed.
    assert_eq!(rt.state.recent_repositories()[1].path, app);
    window_key(&mut rt, Key::Down, plain());
    assert_eq!(rt.state.open_pr.pick, 1);
    assert_eq!(accessible(&rt, "open-pr-repository-1").2, ["checked"]);
    submit_pull_request(&mut rt, "41");
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert_eq!(openings()[5], (app, "#41".to_string()));
}

#[test]
fn a_pull_request_for_another_repository_asks_before_a_draft_is_given_up() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        Some("git@github.com:acme/example-app.git"),
    );
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-97-retry-webhooks",
        PLATFORM_FILE,
        Some("git@github.com:acme/platform.git"),
    );
    let list_file = scratch_home_paths(home.path())
        .recent_file()
        .unwrap()
        .to_path_buf();
    glintdiff_core::recent::RecentRepositories::record(&list_file, &platform, chrono::Utc::now())
        .unwrap();
    let mut state = window_app(home.path(), &app);
    state.open_pr.starter = offline_opening;
    let mut rt = polled_window(state);

    rt.update(|s, _| s.assistant_input = rune::TextEdit::new("what does this"));
    submit_pull_request(&mut rt, "acme/platform#12");
    assert!(rt.state.switch_awaits_answer());
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert!(
        openings().is_empty(),
        "nothing is fetched before the answer"
    );

    // Keep editing: the question to the assistant is still there, in the same repository.
    window_key(&mut rt, Key::Escape, plain());
    assert_eq!(rt.state.assistant_input.text, "what does this");
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    assert!(openings().is_empty());
}

#[test]
fn review_fixes_async_switch_draft_guard_stale_missing_theme_and_parent_repo() {
    let home = tempfile::tempdir().unwrap();
    let repos = tempfile::tempdir().unwrap();
    let app = scratch_repository(
        repos.path(),
        "example-app",
        "feature/proj-128-csv-export",
        APP_FILE,
        Some("git@github.com:acme/example-app.git"),
    );
    let platform = scratch_repository(
        repos.path(),
        "platform",
        "feature/proj-97-retry-webhooks",
        PLATFORM_FILE,
        Some("git@github.com:acme/platform.git"),
    );

    // 1. Background switching does not block the UI thread: `open_repository` returns with a
    //    background job pending, and polling completes the switch.
    let state = AppState::from_config_in_background_at(
        repo_config(&app),
        &scratch_home_paths(home.path()),
        false,
    )
    .with_recent_repositories();
    let mut rt = polled_window(state);
    let started = std::time::Instant::now();
    while rt.state.is_loading() {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(5));
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, _| s.open_repository(platform.clone()));
    assert!(
        rt.state.is_opening_repository(),
        "background window probes/opens off the UI thread"
    );
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&app)));
    let started = std::time::Instant::now();
    while open_repository_path(&rt.state) != Some(canonical(&platform)) {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(5));
        rt.frame(1.0 / 60.0);
    }
    assert!(!rt.state.is_opening_repository());

    // 2. File -> Open Pull Request and the palette refuse to wipe an unsaved comment draft.
    let mut rt = polled_window(window_app(home.path(), &app));
    rt.update(|s, _| {
        s.open_composer(None, None);
        s.composer_body = rune::TextEdit::new("Unsaved comment draft");
        s.open_pull_request_prompt();
    });
    assert!(rt.state.composer_open && !rt.state.open_pr.open);
    assert_eq!(rt.state.composer_body.text, "Unsaved comment draft");
    rt.update(|s, _| s.open_palette());
    assert!(rt.state.composer_open && !rt.state.palette_open);
    // Closing the composer explicitly clears its text.
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.composer_open && rt.state.composer_body.text.is_empty());

    // 3. A previewed theme in the theme picker is cancelled on switch, not leaked.
    let original_theme = rt.state.theme_spec.clone();
    rt.update(|s, _| {
        s.open_theme_picker(true);
        s.preview_theme_spec("nord", true);
        assert_eq!(s.theme_spec, "nord");
        s.open_repository(platform.clone());
    });
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
    assert_eq!(rt.state.theme_spec, original_theme);

    // 4. A stale "Missing" glance never blocks Open Recent once the folder is back.
    let drive = repos.path().join("removable");
    let list_file = scratch_home_paths(home.path())
        .recent_file()
        .unwrap()
        .to_path_buf();
    glintdiff_core::recent::RecentRepositories::record(&list_file, &drive, chrono::Utc::now())
        .unwrap();
    let mut rt = polled_window(start_page_app(home.path()));
    assert!(
        rt.state
            .start
            .glance(&drive)
            .and_then(|g| g.problem())
            .is_some()
    );
    // Drive comes back (becomes a real clone) without returning to the start page first.
    let _ = scratch_repository(
        repos.path(),
        "removable",
        "feature/proj-5-drive",
        APP_FILE,
        None,
    );
    rt.update(|s, _| s.open_recent(&drive));
    frames(&mut rt);
    assert_eq!(open_repository_path(&rt.state), Some(canonical(&drive)));

    // 5. A recent entry whose own `.git` was removed inside a parent repo does not open the
    //    parent repo.
    let nested = app.join("sub-package");
    std::fs::create_dir_all(&nested).unwrap();
    glintdiff_core::recent::RecentRepositories::record(&list_file, &nested, chrono::Utc::now())
        .unwrap();
    let mut rt = polled_window(start_page_app(home.path()));
    rt.update(|s, _| s.open_recent(&nested));
    frames(&mut rt);
    assert!(rt.state.shows_start_page());
    assert!(
        rt.state
            .status_message
            .as_deref()
            .is_some_and(|m| m.contains("no Git repository any more"))
    );

    // 6. Turning remember_recent_repositories off in config.toml deletes recent.json on start.
    let home_off = tempfile::tempdir().unwrap();
    let paths_off = scratch_home_paths(home_off.path());
    let file_off = paths_off.recent_file().unwrap().to_path_buf();
    glintdiff_core::recent::RecentRepositories::record(&file_off, &app, chrono::Utc::now())
        .unwrap();
    assert!(file_off.exists());
    let mut cfg = glintdiff_core::config::AppConfig::default();
    cfg.ui.remember_recent_repositories = false;
    paths_off.save(&cfg).unwrap();
    let _ = start_page_app(home_off.path());
    assert!(
        !file_off.exists(),
        "starting with remember_recent_repositories = false deletes recent.json"
    );
}

#[test]
fn commit_mode_from_the_command_line_is_named_in_the_status_bar() {
    let fx = create_fixture();
    std::fs::write(fx.config.repo_path.join("notes.txt"), "uncommitted\n").unwrap();
    let config = GuiConfig {
        target: DiffTarget::SingleCommit { rev: "HEAD".into() },
        ..fx.config.clone()
    };
    let state = AppState::from_config_with_app_config(
        config,
        glintdiff_core::config::AppConfig::default(),
        glintdiff_core::theme::ThemeRegistry::builtin(),
        false,
    );
    let mut rt = runtime(state, true);

    // The review holds the commit's two files, not the uncommitted one.
    assert_eq!(rt.state.summary.total_files, 2);
    assert_eq!(text_of_key(&rt, "status-target"), "Commit HEAD");

    // Leaving the mode removes the label: the toolbar buttons name every other mode.
    click(&mut rt, "mode-branch");
    rt.frame(16.0);
    assert_eq!(rt.state.config.target, DiffTarget::BranchAndWorkingTree);
    assert_eq!(rt.state.summary.total_files, 3);
    assert!(rt.find("status-target").is_none());
}

/// The fixture on branch `feature/proj-1234-fix-login`, with a GitHub remote, a `PROJ-` pattern,
/// a commit that says `Fixes #37`, and a cached pull request whose text names more issues.
fn create_issue_fixture() -> Fixture {
    use chrono::Utc;
    use glintdiff_core::ReviewWorkspace;
    use glintdiff_core::autolinks::Autolink;
    use glintdiff_core::providers::{IssueInfo, PullRequestInfo};

    let fx = create_fixture();
    let repo = fx.config.repo_path.clone();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["remote", "add", "origin", "git@github.com:acme/widgets.git"]);
    git(&["checkout", "-b", "feature/proj-1234-fix-login"]);
    std::fs::write(repo.join("tests/pricing_test.rs"), "// decoded\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "Decode UTF-8 input", "-m", "Fixes #37"]);

    let ws = ReviewWorkspace::open(&repo, None, DiffTarget::BranchAndWorkingTree).unwrap();
    ws.store
        .upsert_autolink(&Autolink {
            key_prefix: "PROJ-".into(),
            url_template: "https://jira.example.com/browse/PROJ-<num>".into(),
            is_alphanumeric: false,
        })
        .unwrap();
    ws.store
        .upsert_pr_cache(
            ws.session.id,
            &PullRequestInfo {
                provider: "github".into(),
                number: 108,
                url: "https://github.com/acme/widgets/pull/108".into(),
                title: "PROJ-1234: fix the login loop".into(),
                body: "Closes #37.\nSee PROJ-9 for background.".into(),
                base_ref: "main".into(),
                head_ref: "feature/proj-1234-fix-login".into(),
                state: "open".into(),
                checks: Vec::new(),
                threads: Vec::new(),
                fetched_at: Utc::now(),
                ..Default::default()
            },
        )
        .unwrap();
    ws.store
        .upsert_issue_cache(&IssueInfo {
            fetched_at: Utc::now(),
            ..IssueInfo::new(
                glintdiff_core::issues::IssueId::from_legacy(
                    "github",
                    "https://github.com/acme/widgets/issues/37",
                    "#37",
                    None,
                ),
                "#37",
                "github",
                "https://github.com/acme/widgets/issues/37",
                "Login loops on an expired session",
                glintdiff_core::issues::state::github_issue_state("open", None),
            )
        })
        .unwrap();
    fx
}

/// Clicks the element keyed `key` and returns the addresses the app asked to open.
fn click_for_urls(rt: &mut Runtime<AppState>, key: &str) -> Vec<String> {
    let _ = rt.take_url_requests();
    click(rt, key);
    rt.frame(1.0 / 60.0);
    rt.take_url_requests()
}

#[test]
fn the_toolbar_and_the_pr_tab_link_the_pull_request_and_every_issue() {
    const JIRA_1234: &str = "https://jira.example.com/browse/PROJ-1234";
    const GITHUB_37: &str = "https://github.com/acme/widgets/issues/37";
    const PR_108: &str = "https://github.com/acme/widgets/pull/108";

    let fx = create_issue_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::PrAndIssues;
    let mut rt = runtime(state, true);

    // Toolbar: the review's own pull request and its primary issue open in the browser.
    assert_eq!(text_of_key(&rt, "toolbar-pr-link"), "PR #108");
    assert_eq!(text_of_key(&rt, "toolbar-issue-link"), "PROJ-1234");
    assert_eq!(click_for_urls(&mut rt, "toolbar-pr-link"), [PR_108]);
    assert_eq!(click_for_urls(&mut rt, "toolbar-issue-link"), [JIRA_1234]);

    // PR tab: the PR number, then the issues with where each one was found.
    assert_eq!(click_for_urls(&mut rt, "pr-link"), [PR_108]);
    assert_eq!(text_of_key(&rt, "issue-link-0"), "PROJ-1234");
    assert_eq!(text_of_key(&rt, "issue-origin-0"), "from the branch name");
    assert_eq!(text_of_key(&rt, "issue-link-1"), "#37");
    assert_eq!(
        text_of_key(&rt, "issue-origin-1"),
        "PR description, commit message"
    );
    assert_eq!(click_for_urls(&mut rt, "issue-link-0"), [JIRA_1234]);
    assert_eq!(click_for_urls(&mut rt, "issue-link-1"), [GITHUB_37]);
    let drawn = drawn_text(&rt);
    for expected in [
        "PRIMARY ISSUE",
        "RELATED (2)",
        "Login loops on an expired session",
        "[open]",
        // The description is one paragraph now: its line break is a space.
        ". See ",
        " for background.",
    ] {
        assert!(drawn.contains(expected), "missing {expected:?} in\n{drawn}");
    }
    // `UTF-8` in the commit subject is not an issue once a pattern is stored.
    assert!(!drawn.contains("UTF-8"), "{drawn}");
    assert_eq!(
        rt.state
            .external
            .issue_keys
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["PROJ-1234", "#37", "PROJ-9"]
    );

    // Only web addresses are ever handed to the browser.
    rt.update(|s, tx| s.open_link("javascript:alert(1)", tx));
    assert!(rt.take_url_requests().is_empty());
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Not opening javascript:alert(1): not a web address")
    );

    // The assistant is told the primary issue, its source and its address.
    let context = rt.state.assistant_context().render();
    assert!(
        context.contains(&format!(
            "Primary issue: PROJ-1234 (from the branch name) {JIRA_1234}"
        )),
        "{context}"
    );
}

#[test]
fn the_primary_issue_is_pinned_and_cleared_by_hand_and_the_choice_persists() {
    use glintdiff_core::references::IssuePin;

    let fx = create_issue_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::PrAndIssues;
    let mut rt = runtime(state, true);
    assert_eq!(text_of_key(&rt, "issue-pin-1-label"), "Pin");

    // Pin the related GitHub issue: it becomes the primary one, in the tab and the toolbar.
    click(&mut rt, "issue-pin-1");
    rt.frame(1.0 / 60.0);
    let primary = rt.state.external.primary_issue.clone().unwrap();
    assert_eq!((primary.key.as_str(), primary.pinned), ("#37", true));
    assert_eq!(text_of_key(&rt, "issue-link-0"), "#37");
    assert_eq!(text_of_key(&rt, "issue-origin-0"), "pinned by you");
    assert_eq!(text_of_key(&rt, "issue-pin-0-label"), "Unpin");
    assert_eq!(text_of_key(&rt, "toolbar-issue-link"), "#37");

    // A restart keeps the choice.
    let restarted = AppState::from_config(fx.config.clone(), false);
    assert_eq!(restarted.external.issue_pin, IssuePin::Pinned("#37".into()));
    assert_eq!(restarted.external.primary_issue.unwrap().key, "#37");

    // Unpin: deduced from the branch name again.
    click(&mut rt, "issue-pin-0");
    rt.frame(1.0 / 60.0);
    assert_eq!(text_of_key(&rt, "issue-link-0"), "PROJ-1234");
    assert_eq!(rt.state.external.issue_pin, IssuePin::Auto);

    // No primary issue: the references stay listed, the toolbar shows none.
    click(&mut rt, "btn-issue-clear");
    rt.frame(1.0 / 60.0);
    assert!(rt.state.external.primary_issue.is_none());
    assert!(rt.find("issue-cleared").is_some());
    assert!(rt.find("toolbar-issue-link").is_none());
    assert!(drawn_text(&rt).contains("RELATED (3)"));
    let restarted = AppState::from_config(fx.config.clone(), false);
    assert_eq!(restarted.external.issue_pin, IssuePin::Cleared);

    click(&mut rt, "btn-issue-auto");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.external.primary_issue.as_ref().unwrap().key,
        "PROJ-1234"
    );
}

#[test]
fn a_key_without_a_pattern_or_a_known_address_is_not_a_link() {
    let fx = create_fixture();
    let repo = fx.config.repo_path.clone();
    let out = Command::new("git")
        .args(["checkout", "-b", "feat/PROJ-303-review-ui"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(out.status.success());

    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::PrAndIssues;
    let mut rt = runtime(state, true);
    assert_eq!(text_of_key(&rt, "issue-link-0"), "PROJ-303");
    assert_eq!(
        text_of_key(&rt, "issue-origin-0"),
        "from the branch name · no link"
    );
    assert!(click_for_urls(&mut rt, "issue-link-0").is_empty());
    assert!(click_for_urls(&mut rt, "toolbar-issue-link").is_empty());
    assert!(rt.find("toolbar-pr-link").is_none());
}

const ISSUE_58_DESCRIPTION: &str = "\
<!-- Template: describe the change. -->
## Summary

Closes #37. Refreshed **before** the redirect, see the
[design note](https://example.com/design) and PROJ-9.

- [x] Refresh the cookie
- [ ] Remove the old route

| Case | After |
|------|-------|
| Expired | one redirect |

```rust
fn redirect() {}
```

<details>
<summary>How to test</summary>

Open https://staging.example.com/account.

</details>

![Login screen](https://img.example.com/login.png)
";

/// The issue fixture on the PR tab, with `body` as the description of its pull request.
fn pr_tab_with_description(fx: &Fixture, body: &str) -> Runtime<AppState> {
    let mut state = AppState::from_config(fx.config.clone(), false);
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    let mut context = state.external.clone();
    context
        .pull_request
        .as_mut()
        .expect("the fixture's pull request")
        .body = body.to_string();
    state.set_external(context);
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::PrAndIssues;
    runtime(state, true)
}

/// A description is not a file: one that starts like front matter is the Markdown it always
/// was, and the card of the file preview never shows on the PR tab.
#[test]
fn a_description_that_starts_with_a_rule_is_not_front_matter() {
    let fx = create_issue_fixture();
    let rt = pr_tab_with_description(&fx, "---\nname: verify\n---\n\nBody of the description.\n");
    assert!(rt.find("pr-description").is_some());
    assert!(rt.find(crate::front_matter_ui::CARD_KEY).is_none());
    let drawn = drawn_text(&rt);
    // The second `---` underlines the line above it: a heading, as before.
    assert!(drawn.contains("name: verify"), "{drawn}");
    assert!(drawn.contains("Body of the description."), "{drawn}");
    assert!(matches!(
        &rt.state.pr_description,
        Description::Markdown(prepared) if prepared.starts_with("---\nname: verify\n---")
    ));
}

#[test]
fn the_pr_card_renders_the_description_as_markdown() {
    let fx = create_issue_fixture();
    let mut rt = pr_tab_with_description(&fx, ISSUE_58_DESCRIPTION);
    assert!(rt.find("pr-description").is_some());

    // Formatted, not markup: heading, task list, table, code and the details block.
    let drawn = drawn_text(&rt);
    for expected in [
        "Summary",
        "Refresh the cookie",
        "Remove the old route",
        "Case",
        "one redirect",
        "fn redirect() {}",
        "▸ How to test",
        "[image: Login screen]",
    ] {
        assert!(drawn.contains(expected), "missing {expected:?} in\n{drawn}");
    }
    for markup in [
        "## Summary",
        "**before**",
        "- [x]",
        "|---",
        "```",
        "<!--",
        "Template",
        "<details>",
        "<summary>",
        "![Login",
        "](https://",
    ] {
        assert!(!drawn.contains(markup), "{markup:?} is drawn in\n{drawn}");
    }

    // Markdown links, written-out addresses and the image open in the browser.
    for url in [
        "https://example.com/design",
        "https://staging.example.com/account",
        "https://img.example.com/login.png",
    ] {
        assert_eq!(click_for_urls(&mut rt, url), [url], "{url}");
    }
    // References are links to where the resolver says, as everywhere else.
    let Description::Markdown(prepared) = &rt.state.pr_description else {
        panic!("{:?}", rt.state.pr_description);
    };
    assert!(
        prepared.contains("[\\#37](<https://github.com/acme/widgets/issues/37>)"),
        "{prepared}"
    );
    assert!(
        prepared.contains("[PROJ\\-9](<https://jira.example.com/browse/PROJ-9>)"),
        "{prepared}"
    );
    // Nothing was read for the image: it is a link, not a picture.
    assert_eq!(rt.state.preview.markdown_image_count(), 0);
    assert!(!rt.elements().iter().any(|e| e.role == "image"));

    // The same context again is not prepared again, and a changed one is.
    let before = rt.state.pr_description.clone();
    let same = rt.state.external.clone();
    rt.update(|s, _| s.set_external(same));
    assert_eq!(rt.state.pr_description, before);
    let mut changed = rt.state.external.clone();
    changed.pull_request.as_mut().unwrap().body = "Now **short**.".into();
    rt.update(|s, _| s.set_external(changed));
    rt.frame(1.0 / 60.0);
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("Now short."), "{drawn}");
    assert!(!drawn.contains("How to test"), "{drawn}");
}

#[test]
fn a_description_cannot_name_a_file_or_anything_but_a_web_address() {
    let fx = create_issue_fixture();
    let repo = fx.config.repo_path.clone();
    std::fs::write(repo.parent().unwrap().join("secret.md"), "# Secret\n").unwrap();
    let mut rt = pr_tab_with_description(
        &fx,
        "[up](../secret.md) [enc](%2e%2e/secret.md) [repo](src/pricing.rs) \
         [abs](/etc/passwd) [file](file:///etc/passwd) [js](javascript:alert(1))\n\n\
         ![pic](../secret.png) <img src=\"file:///etc/hosts\" alt=\"hosts\">\n\n\
         [web](https://example.com/ok)\n",
    );
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("up enc repo abs file js"), "{drawn}");
    assert!(drawn.contains("[image: pic]"), "{drawn}");
    assert!(drawn.contains("[image: hosts]"), "{drawn}");

    // The only link left is the web address; no other destination reached the view.
    for gone in [
        "../secret.md",
        "%2e%2e/secret.md",
        "src/pricing.rs",
        "/etc/passwd",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "../secret.png",
        "file:///etc/hosts",
    ] {
        assert!(rt.find(gone).is_none(), "{gone} is still a link");
        assert!(
            !format!("{:?}", rt.state.pr_description).contains(gone),
            "{gone} is still in the prepared description"
        );
    }
    let selected = rt.state.selected_path.clone();
    assert_eq!(
        click_for_urls(&mut rt, "https://example.com/ok"),
        ["https://example.com/ok"]
    );
    // Following a link of the description never opens a file of the repository.
    assert_eq!(rt.state.selected_path, selected);
    assert!(rt.state.source_view.is_none());
    assert_eq!(rt.state.preview.markdown_image_count(), 0);
}

#[test]
fn an_oversized_description_is_plain_text_with_a_note_in_the_desktop_app() {
    use glintdiff_core::description::MAX_DESCRIPTION_BYTES;

    let fx = create_issue_fixture();
    let line = "## Title [a](https://example.com/x)\n";
    let body = line.repeat(MAX_DESCRIPTION_BYTES / line.len() + 1);
    let rt = pr_tab_with_description(&fx, &body);
    assert_eq!(
        text_of_key(&rt, "pr-description-note"),
        "This description is larger than 256.0 KiB, which is too large to format. Showing the \
         first 64.0 KiB as plain text."
    );
    let plain = text_of_key(&rt, "pr-description-plain");
    assert!(plain.starts_with(line), "{}", &plain[..80]);
    assert!(plain.len() <= glintdiff_core::description::MAX_PLAIN_DESCRIPTION_BYTES);
    assert!(rt.find("https://example.com/x").is_none());
}

#[test]
fn the_description_scenes_show_a_formatted_description_and_the_fallback() {
    let fx = create_fixture();
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    let scene = |name: &str| {
        SCENES
            .iter()
            .find(|(scene, _)| *scene == name)
            .unwrap_or_else(|| panic!("no scene {name}"))
            .1
    };
    let setup = scene("pr-description");
    rt.update(|s, _| setup(s));
    rt.frame(1.0 / 60.0);
    let drawn = drawn_text(&rt);
    for expected in ["Checklist", "Behaviour", "Expired session", "▸ How to test"] {
        assert!(drawn.contains(expected), "missing {expected:?} in\n{drawn}");
    }
    assert!(!drawn.contains("## Checklist"), "{drawn}");
    assert!(!drawn.contains("Thanks for the pull request"), "{drawn}");
    assert!(rt.find("https://example.com/design/sessions").is_some());

    let setup = scene("pr-description-plain");
    rt.update(|s, _| setup(s));
    rt.frame(1.0 / 60.0);
    assert!(text_of_key(&rt, "pr-description-note").contains("too large to format"));
    assert!(text_of_key(&rt, "pr-description-plain").contains("## Checklist"));
}

const ISSUE_89_DESCRIPTION: &str = "\
## Summary

Closes #37.

> [!NOTE]
> The refresh happens once per request; see #9.

> [!CAUTION]
> <script>alert(1)</script>Rolling back needs the old key: ![Key](https://example.com/key.png)
> and [the runbook](https://example.com/runbook), never [this](file:///etc/passwd).

> [!DANGER]
> Not a kind.
";

/// A description is drawn the way a file is: its alerts are callouts. What a description may
/// do does not change inside one: no HTML, no image, web links only.
#[test]
fn alerts_in_a_description_are_callouts_on_the_pr_card() {
    let fx = create_issue_fixture();
    let mut rt = pr_tab_with_description(&fx, ISSUE_89_DESCRIPTION);
    assert!(rt.find("pr-description").is_some());
    assert_eq!(drawn_alerts(&rt), ["Note", "Caution"]);

    let drawn = drawn_text(&rt);
    assert!(!drawn.contains("[!NOTE]"), "{drawn}");
    assert!(!drawn.contains("[!CAUTION]"), "{drawn}");
    assert!(drawn.contains("[!DANGER]"), "{drawn}");
    // The markup of HTML is removed and what it held is text.
    for gone in ["<script>", "</script>", "file:///etc/passwd"] {
        assert!(!drawn.contains(gone), "{gone} in\n{drawn}");
    }
    assert!(drawn.contains("[image: Key]"), "{drawn}");
    assert_eq!(rt.state.preview.markdown_image_count(), 0);
    assert!(!rt.elements().iter().any(|e| e.role == "image"));

    // A reference inside a callout is the link it is outside one.
    assert!(
        rt.find("https://github.com/acme/widgets/issues/9")
            .is_some()
    );
    assert!(rt.find("https://example.com/runbook").is_some());
    assert!(rt.find("file:///etc/passwd").is_none());

    // The description is cut when it is set, not when it is drawn: the same context again
    // leaves it alone, and another description is cut anew.
    let before = rt.state.pr_description_document.clone();
    assert_eq!(before.alerts().count(), 2);
    let same = rt.state.external.clone();
    rt.update(|s, _| s.set_external(same));
    assert_eq!(rt.state.pr_description_document, before);
    let mut changed = rt.state.external.clone();
    changed.pull_request.as_mut().unwrap().body = "> [!TIP]\n> Now short.".into();
    rt.update(|s, _| s.set_external(changed));
    rt.frame(1.0 / 60.0);
    assert_eq!(drawn_alerts(&rt), ["Tip"]);

    // A description too large to format is plain text, alerts and all.
    let mut large = rt.state.external.clone();
    let filler = "> [!NOTE]\n> A line of a description that is far too long to format.\n\n";
    let times = glintdiff_core::description::MAX_DESCRIPTION_BYTES / filler.len() + 1;
    large.pull_request.as_mut().unwrap().body = filler.repeat(times);
    rt.update(|s, _| s.set_external(large));
    rt.frame(1.0 / 60.0);
    assert!(drawn_alerts(&rt).is_empty());
    assert_eq!(rt.state.pr_description_document.alerts().count(), 0);
    assert!(text_of_key(&rt, "pr-description-plain").contains("[!NOTE]"));
}

#[test]
fn the_alerts_scene_of_the_pr_card_shows_every_kind() {
    use glintdiff_core::markdown::AlertKind;

    let fx = create_issue_fixture();
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    let setup = SCENES
        .iter()
        .find(|(scene, _)| *scene == "pr-alerts")
        .expect("the pr-alerts scene")
        .1;
    rt.update(|s, _| setup(s));
    rt.frame(1.0 / 60.0);
    let titles: Vec<&str> = AlertKind::ALL.iter().map(|kind| kind.title()).collect();
    assert_eq!(drawn_alerts(&rt), titles);
    assert!(drawn_text(&rt).contains("An ordinary quote stays a quote."));
}

/// The desktop app with the `comments-markdown` scene applied: the canned Markdown comments
/// on the file in the pane, in its diff and in the Comments tab.
fn markdown_comments_runtime(fx: &Fixture) -> Runtime<AppState> {
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    let setup = SCENES
        .iter()
        .find(|(scene, _)| *scene == "comments-markdown")
        .expect("the comments-markdown scene")
        .1;
    rt.update(|s, _| setup(s));
    settle_frames(&mut rt);
    rt
}

#[test]
fn comment_and_reply_bodies_are_markdown_in_the_diff_and_the_comments_tab_in_the_desktop_app() {
    let fx = create_issue_fixture();
    let mut rt = markdown_comments_runtime(&fx);
    // The card in the diff and the card in the Comments tab, each with its alert.
    assert_eq!(drawn_alerts(&rt), ["Warning", "Warning"]);
    let drawn = drawn_text(&rt);
    for written in ["`parse`", "**and**", "[!WARNING]", "```", "](https"] {
        assert!(!drawn.contains(written), "{written:?} in\n{drawn}");
    }
    assert!(drawn.contains("↳ assistant (agent)"), "{drawn}");
    assert!(rt.find("https://example.com/guide").is_some());
    // A reference in a body links as it does in a description.
    assert!(
        rt.find("https://github.com/acme/widgets/issues/37")
            .is_some()
    );
    // Resolving stays the reviewer's button on the card.
    assert!(rt.find("resolve-btn--3").is_some());

    // The bodies were prepared when the comments were set, and a frame prepares nothing:
    // the same prepared body is drawn frame after frame.
    let body = rt.state.all_comments[0].body.clone();
    let prepared = rt
        .state
        .comment_bodies
        .get(&body)
        .cloned()
        .expect("prepared");
    assert_eq!(prepared.document.alerts().count(), 1);
    let kept = rt.state.comment_bodies.len();
    settle_frames(&mut rt);
    assert_eq!(rt.state.comment_bodies.get(&body), Some(&prepared));
    assert_eq!(rt.state.comment_bodies.len(), kept);
}

#[test]
fn a_stored_comment_is_prepared_when_loaded_and_its_markup_stays_inert() {
    let fx = create_issue_fixture();
    let body =
        "Use `checked_add` <script>x</script> ![logo](https://e.com/l.png) [file](../secret)";
    {
        let ws = glintdiff_core::ReviewWorkspace::open(
            &fx.config.repo_path,
            None,
            DiffTarget::BranchAndWorkingTree,
        )
        .unwrap();
        ws.store
            .add_comment(&NewComment {
                session_id: ws.session.id,
                path: None,
                anchor_kind: AnchorKind::Branch,
                side: DiffSide::New,
                start_line: None,
                end_line: None,
                hunk_hash: None,
                label: "change".into(),
                blocking: false,
                body: body.into(),
                snippet: None,
            })
            .unwrap();
    }
    let state = AppState::from_config(fx.config.clone(), false);
    // Prepared with the load, before anything is drawn.
    assert!(state.comment_bodies.get(body).is_some());
    // What is stored, exported and handed to agents is the text as written.
    assert_eq!(state.all_comments[0].body, body);
    let mut rt = runtime(state, true);
    rt.update(|s, _| {
        s.inspector_open = true;
        s.inspector_tab = crate::InspectorTab::Comments;
    });
    settle_frames(&mut rt);
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("checked_add"), "{drawn}");
    assert!(drawn.contains("[image: logo]"), "{drawn}");
    for gone in ["<script>", "`checked_add`", "../secret"] {
        assert!(!drawn.contains(gone), "{gone} in\n{drawn}");
    }
    assert!(!rt.elements().iter().any(|e| e.role == "image"));
    assert!(rt.find("../secret").is_none());
}

#[test]
fn an_oversized_comment_is_plain_text_under_a_note() {
    let fx = create_issue_fixture();
    let mut rt = markdown_comments_runtime(&fx);
    let filler = "> [!NOTE]\n> A line of a comment that is far too long to format.\n\n";
    let large =
        filler.repeat(glintdiff_core::description::MAX_DESCRIPTION_BYTES / filler.len() + 1);
    rt.update(|s, _| {
        s.all_comments[0].body = large.clone();
        if let Some(focused) = &mut s.focused {
            focused.comments[0].body = large.clone();
        }
        s.main_rows_changed();
    });
    settle_frames(&mut rt);
    assert!(drawn_alerts(&rt).is_empty(), "{:?}", drawn_alerts(&rt));
    let note = text_of_key(&rt, "comment-body-note");
    assert!(note.starts_with("This comment is larger than"), "{note}");
    assert!(text_of_key(&rt, "comment-body-plain").contains("[!NOTE]"));
}

#[test]
fn the_threads_scene_draws_thread_bodies_as_markdown() {
    let fx = create_issue_fixture();
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    let setup = SCENES
        .iter()
        .find(|(scene, _)| *scene == "pr-threads")
        .expect("the pr-threads scene")
        .1;
    rt.update(|s, _| setup(s));
    settle_frames(&mut rt);
    assert_eq!(drawn_alerts(&rt), ["Tip"]);
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("@reviewer"), "{drawn}");
    assert!(!drawn.contains("**setting**"), "{drawn}");
    assert!(
        rt.find("https://jira.example.com/browse/PROJ-1180")
            .is_some()
    );
}

#[test]
fn markdown_comment_cards_above_a_line_do_not_move_it_once_it_landed() {
    use crate::preview::DIFF_SCROLL_KEY;

    // Markdown cards under the first two changes of the long file: rows whose height is known
    // only once they are laid out.
    let fx = create_rows_fixture(0);
    {
        let ws = glintdiff_core::ReviewWorkspace::open(
            &fx.config.repo_path,
            None,
            DiffTarget::BranchAndWorkingTree,
        )
        .unwrap();
        for line in [LONG_EDITS[0], LONG_EDITS[1]] {
            for comment in glintdiff_core::store::sample_markdown_comments(LONG) {
                ws.store
                    .add_comment(&NewComment {
                        session_id: ws.session.id,
                        path: Some(LONG.into()),
                        anchor_kind: AnchorKind::Line,
                        side: DiffSide::New,
                        start_line: Some(line as u32),
                        end_line: Some(line as u32),
                        hunk_hash: None,
                        label: "change".into(),
                        blocking: false,
                        body: comment.body,
                        snippet: None,
                    })
                    .unwrap();
            }
        }
    }
    let mut rt = rows_runtime(&fx, WIDE);
    rt.update(|s, _| s.diff_layout = DiffLayoutMode::Unified);
    settle_frames(&mut rt);
    for (target, what) in [
        (LONG_EDITS[2] as u32, "below both cards"),
        ((LONG_EDITS[0] + 20) as u32, "between the cards"),
    ] {
        // From another file, so that none of the cards above the line has been measured.
        rt.update(|s, _| s.select_file(WIDE));
        settle_frames(&mut rt);
        rt.update(|s, tx| {
            s.navigate_to_target(LONG.to_string(), target, DiffSide::New, true, Some(tx))
        });
        let key = rt.state.diff_line_key(DiffSide::New, target);
        lands_and_stays(&mut rt, DIFF_SCROLL_KEY, &key, what);
        let cards = rt.state.focused.as_ref().map_or(0, |f| f.comments.len());
        assert_eq!(cards, 2, "{what}");
    }
}

#[test]
fn a_pull_request_opened_by_number_shows_its_description_formatted_in_the_desktop_app() {
    use glintdiff_core::providers::PullRequestInfo;
    use glintdiff_core::pull_request::OpenedPullRequest;

    let fx = create_fixture();
    let key = fetch_pull_request_locally(&fx);
    let ws = glintdiff_core::ReviewWorkspace::open(&fx.config.repo_path, None, key.target())
        .expect("the fetched pull request opens");
    ws.store
        .upsert_pr_cache(
            ws.session.id,
            &PullRequestInfo {
                body: "## Why\n\n- [x] **Clamp** the percentage\n".into(),
                ..rt_pull_request(&fx, &key)
            },
        )
        .unwrap();
    drop(ws);

    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    assert!(rt.state.pr_description.is_empty());
    let opened = OpenedPullRequest {
        key: key.clone(),
        target: key.target(),
        pull_request: rt_pull_request(&fx, &key),
        head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
        head_in_fork: false,
        notices: Vec::new(),
    };
    rt.update(|s, _| {
        s.finish_open_pull_request(Ok(opened));
        s.inspector_open = true;
        s.inspector_tab = crate::InspectorTab::PrAndIssues;
    });
    rt.frame(1.0 / 60.0);
    let drawn = drawn_text(&rt);
    assert!(drawn.contains("Why"), "{drawn}");
    assert!(drawn.contains("Clamp the percentage"), "{drawn}");
    assert!(!drawn.contains("## Why"), "{drawn}");
    assert!(!drawn.contains("- [x]"), "{drawn}");
}

#[test]
fn the_issues_scene_and_assistant_answers_link_references() {
    use glintdiff_core::assistant::AssistantEvent;

    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = runtime(state, true);
    let (_, setup) = SCENES
        .iter()
        .find(|(name, _)| *name == "issues")
        .expect("the issues scene");
    rt.update(|s, _| setup(s));
    rt.frame(1.0 / 60.0);
    assert_eq!(text_of_key(&rt, "toolbar-pr-link"), "PR #42");
    assert_eq!(text_of_key(&rt, "issue-link-0"), "PROJ-1234");
    assert_eq!(text_of_key(&rt, "issue-link-2"), "acme/platform#12");
    assert_eq!(
        click_for_urls(&mut rt, "issue-link-2"),
        ["https://github.com/acme/platform/issues/12"]
    );

    // An answer that names issues: the references in it resolve to the same addresses.
    rt.update(|s, _| {
        s.inspector_tab = crate::InspectorTab::Assistant;
        s.assistant.begin_turn("Which issue is this?");
        s.assistant.apply(&AssistantEvent::TextDelta(
            "It implements PROJ-1234 and closes #37.".into(),
        ));
        s.assistant.finish(None);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("assistant-answer-1").is_some());
    let linked: Vec<(String, Option<String>)> = rt
        .state
        .external
        .links
        .segments("It implements PROJ-1234 and closes #37.")
        .into_iter()
        .map(|seg| (seg.text.to_string(), seg.url))
        .collect();
    assert_eq!(
        linked[1],
        (
            "PROJ-1234".to_string(),
            Some("https://jira.example.com/browse/PROJ-1234".to_string())
        )
    );
    assert_eq!(
        linked[3].1.as_deref(),
        Some("https://github.com/acme/widgets/issues/37")
    );
}

/// Makes pull request #7 of `origin` look fetched in the fixture repository: its head is the
/// feature commit and its base is `main`, as `glintdiff_core::pull_request` leaves them. `main`
/// is then checked out with a local edit, so the working tree is not what the review shows.
fn fetch_pull_request_locally(fx: &Fixture) -> glintdiff_core::pull_request::PullRequestKey {
    use glintdiff_core::providers::PullRequestInfo;
    use glintdiff_core::pull_request::PullRequestKey;

    let repo = &fx.config.repo_path;
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let key = PullRequestKey::new("origin", 7).unwrap();
    git(&[
        "update-ref",
        &key.head_ref(),
        "refs/heads/feat/safe-discount",
    ]);
    git(&["update-ref", &key.base_ref(), "refs/heads/main"]);
    git(&["checkout", "main"]);
    std::fs::write(repo.join("src/pricing.rs"), "// local work in progress\n").unwrap();

    let ws = glintdiff_core::ReviewWorkspace::open(repo, None, key.target()).unwrap();
    ws.store
        .upsert_pr_cache(
            ws.session.id,
            &PullRequestInfo {
                provider: "github".into(),
                number: 7,
                url: "https://github.com/acme/app/pull/7".into(),
                title: "feat: clamp discount percentage".into(),
                body: "Clamps the percentage.".into(),
                base_ref: "main".into(),
                head_ref: "feat/safe-discount".into(),
                state: "open".into(),
                checks: Vec::new(),
                threads: Vec::new(),
                fetched_at: chrono::Utc::now(),
                ..Default::default()
            },
        )
        .unwrap();
    key
}

#[test]
fn open_pull_request_prompt_shows_input_fetching_and_error_states() {
    let fx = create_fixture();
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    assert!(rt.find("open-pr-dialog").is_none());

    // `#` opens the prompt with its input.
    press_key(&mut rt, "#");
    assert!(rt.state.open_pr.open);
    assert!(rt.find("open-pr-dialog").is_some());
    assert!(rt.find(crate::pull_request_ui::OPEN_PR_INPUT_KEY).is_some());
    assert!(rt.find("open-pr-confirm").is_some());
    assert!(rt.find("open-pr-error").is_none());

    // Text that is not a pull request is refused on the spot, with what to type instead.
    rt.update(|s, _| {
        s.open_pr.input = rune::TextEdit::new("feature/branch");
        s.submit_open_pull_request();
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("open-pr-error").is_some());
    let error = rt.state.open_pr.error.clone().unwrap();
    assert!(
        error.starts_with("'feature/branch' is not a pull request: give its number"),
        "{error}"
    );
    assert!(rt.state.open_pr.fetching.is_none());

    // While a pull request is fetched the input gives way to what is being fetched, and the
    // only button stops it.
    rt.update(|s, _| {
        s.open_pr.error = None;
        s.open_pr.fetching = Some("acme/app#7".to_string());
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("open-pr-fetching").is_some());
    assert!(rt.find(crate::pull_request_ui::OPEN_PR_INPUT_KEY).is_none());
    assert!(rt.find("open-pr-confirm").is_none());
    assert!(rt.find("open-pr-cancel").is_some());
    // Enter does not start a second fetch.
    rt.update(|s, _| s.submit_open_pull_request());
    assert_eq!(rt.state.open_pr.fetching.as_deref(), Some("acme/app#7"));

    // The host does not know it: the prompt stays open and says why.
    let not_found = "PR #7 was not found in acme/app. Check the number.";
    rt.update(|s, _| s.finish_open_pull_request(Err(not_found.to_string())));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.open_pr.open);
    assert!(rt.state.open_pr.fetching.is_none());
    assert_eq!(rt.state.open_pr.error.as_deref(), Some(not_found));
    assert!(rt.find("open-pr-error").is_some());
    assert!(rt.find(crate::pull_request_ui::OPEN_PR_INPUT_KEY).is_some());

    // Esc closes it; while fetching it also stops the fetch and says so.
    rt.update(|s, _| s.open_pr.fetching = Some("acme/app#7".to_string()));
    let esc = KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &esc, tx);
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open_pr.open);
    assert!(rt.state.open_pr.fetching.is_none());
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Stopped fetching the pull request.")
    );
    assert!(rt.find("open-pr-dialog").is_none());

    // The command palette offers it too.
    let entry = rt
        .state
        .filtered_palette_entries()
        .into_iter()
        .find(|e| e.label.starts_with("Open Pull Request"))
        .expect("palette entry");
    assert_eq!(entry.hint.as_deref(), Some("#"));
    rt.update(|s, _| s.execute_palette_action(entry.action.clone()));
    assert!(rt.state.open_pr.open);
}

#[test]
fn an_opened_pull_request_is_reviewed_from_git_and_the_branch_modes_lead_back() {
    use glintdiff_core::pull_request::OpenedPullRequest;

    let fx = create_fixture();
    // The checked-out branch's review has an assistant conversation of its own.
    let key = fetch_pull_request_locally(&fx);
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    assert!(rt.find("mode-pull-request").is_none());
    let branch_session = rt.state.workspace.as_ref().unwrap().session.id;
    assert_eq!(
        rt.state.workspace.as_ref().unwrap().context.branch_name,
        "main"
    );

    // The fetch finished: the prompt closes and the review is the pull request's.
    let opened = OpenedPullRequest {
        key: key.clone(),
        target: key.target(),
        pull_request: rt_pull_request(&fx, &key),
        head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
        head_in_fork: false,
        notices: vec!["already merged".into()],
    };
    rt.update(|s, _| {
        s.open_pull_request_prompt();
        s.open_pr.fetching = Some("#7".into());
        s.finish_open_pull_request(Ok(opened));
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.open_pr.open);
    assert_eq!(rt.state.config.target, key.target());
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Reviewing PR #7: feat: clamp discount percentage [open] · already merged")
    );
    let ws = rt.state.workspace.as_ref().unwrap();
    assert_eq!(ws.context.branch_name, "PR #7 (origin)");
    assert_eq!(ws.context.base_ref, "main");
    assert_ne!(ws.session.id, branch_session);
    assert!(rt.find("mode-pull-request").is_some());
    assert!(rt.find("open-pr-dialog").is_none());

    // The files are the pull request's two, read from its head: the local edit to the same
    // file is nowhere, in the diff or in the full-file view.
    assert_eq!(rt.state.entries.len(), 2);
    let focused = rt.state.focused.as_ref().expect("a focused file");
    assert_eq!(focused.stat.path, "src/pricing.rs");
    assert!(focused.blobs.new_text.contains("saturating_sub"));
    assert!(!focused.blobs.new_text.contains("local work in progress"));
    rt.update(|s, _| s.open_repo_file("src/pricing.rs", true));
    let source = rt.state.source_view.as_ref().expect("source view");
    assert!(source.blob.text.contains("saturating_sub"));
    assert!(!source.blob.text.contains("local work in progress"));
    assert_eq!(
        rt.state.external.pull_request.as_ref().map(|pr| pr.number),
        Some(7)
    );

    // The assistant is told the files on disk are not what is reviewed.
    assert!(rt.state.assistant_context().files_on_disk_differ);

    // No editor: the file on disk is another version. The buttons are gone and the key says why.
    rt.frame(1.0 / 60.0);
    assert!(rt.find("btn-source-editor").is_none());
    rt.update(|s, _| s.toggle_diff_source_mode());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("btn-open-editor").is_none());
    rt.update(|s, _| s.open_in_editor(1));
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(
            "No editor in a pull request review: the files on disk are the checked-out branch, \
             not the reviewed commit."
        )
    );
    rt.update(|s, _| s.open_path_in_editor("src/pricing.rs", 1));
    assert!(
        rt.state
            .status_message
            .as_deref()
            .unwrap()
            .starts_with("No editor in a pull request review")
    );

    // The prompt starts with the pull request under review: `#` and Enter fetches it again.
    rt.update(|s, _| s.open_pull_request_prompt());
    assert_eq!(
        rt.state.open_pr.input.text,
        "https://github.com/acme/app/pull/7"
    );
    rt.update(|s, _| s.close_open_pull_request());

    // A mode button of the checked-out branch leaves the pull request.
    rt.update(|s, _| s.set_target(DiffTarget::CommittedOnly));
    assert_eq!(rt.state.config.target, DiffTarget::CommittedOnly);
    rt.frame(1.0 / 60.0);
    let ws = rt.state.workspace.as_ref().unwrap();
    assert_eq!(ws.context.branch_name, "main");
    assert_eq!(ws.session.id, branch_session);
    assert!(rt.find("mode-pull-request").is_none());
    assert!(
        rt.state.source_view.is_none(),
        "the other review's file view is gone"
    );
    assert!(rt.state.external.pull_request.is_none());
}

fn rt_pull_request(
    fx: &Fixture,
    key: &glintdiff_core::pull_request::PullRequestKey,
) -> glintdiff_core::providers::PullRequestInfo {
    let ws = glintdiff_core::ReviewWorkspace::open(&fx.config.repo_path, None, key.target())
        .expect("the fetched pull request opens");
    ws.load_cached_external_context()
        .unwrap()
        .pull_request
        .expect("cached pull request")
}

#[test]
fn a_pull_request_that_is_not_fetched_leaves_the_review_as_it_was() {
    let fx = create_fixture();
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    let missing = glintdiff_core::pull_request::PullRequestKey::new("origin", 99).unwrap();
    let selected_before = rt.state.selected_path.clone();
    rt.update(|s, _| s.set_target(missing.target()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.config.target, DiffTarget::BranchAndWorkingTree);
    // The file that was selected still is, and still shows.
    assert_eq!(rt.state.selected_path, selected_before);
    assert!(rt.state.selected_path.is_some());
    assert_eq!(
        rt.state.focused.as_ref().map(|f| f.stat.path.clone()),
        selected_before
    );
    let ws = rt.state.workspace.as_ref().unwrap();
    assert_eq!(ws.target, DiffTarget::BranchAndWorkingTree);
    assert_eq!(ws.context.branch_name, "feat/safe-discount");
    assert_eq!(rt.state.entries.len(), 2);
    let status = rt.state.status_message.clone().unwrap();
    assert!(
        status.contains("PR #99 is not fetched in this repository")
            && status.contains("# in the app, or --pr 99"),
        "{status}"
    );
}

#[test]
fn pr_on_the_command_line_opens_the_window_and_fetches_in_the_background() {
    let fx = create_fixture();
    let mut config = fx.config.clone();
    config.open_pr = Some("7".parse().unwrap());
    let mut state = AppState::from_config(config, false);

    // The window is up on the checked-out branch, with the prompt showing the fetch.
    assert!(state.startup_error.is_none());
    assert_eq!(state.entries.len(), 2);
    assert!(state.open_pr.open);
    assert_eq!(state.open_pr.fetching.as_deref(), Some("#7"));

    // The fixture has no remote, so the background thread answers without any network.
    let started = std::time::Instant::now();
    while !state.poll_open_pull_request() {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "the background fetch never reported back"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(state.open_pr.open, "the prompt stays open with the reason");
    assert!(state.open_pr.fetching.is_none());
    let error = state.open_pr.error.clone().unwrap();
    assert!(
        error.starts_with("Cannot open pull request #7: this repository has no remote"),
        "{error}"
    );
    assert_eq!(state.config.target, DiffTarget::BranchAndWorkingTree);
}

#[test]
fn without_a_repository_the_open_pull_request_prompt_fetches_nothing() {
    // Outside a repository there is no remote to fetch a pull request from: the prompt opens
    // with what `--pr` named, and says what a number needs.
    let non_git = tempfile::tempdir().unwrap();
    let config = GuiConfig {
        repo_path: non_git.path().to_path_buf(),
        cli_base: None,
        target: DiffTarget::BranchAndWorkingTree,
        cli_theme: None,
        open_pr: Some("7".parse().unwrap()),
        view: WorkspaceView::Review,
    };
    let state = AppState::from_config_with_app_config(
        config,
        glintdiff_core::config::AppConfig::default(),
        glintdiff_core::theme::ThemeRegistry::builtin(),
        false,
    )
    .without_repo_argument();
    assert!(state.no_repository);
    assert!(state.open_pr.open);
    assert_eq!(state.open_pr.input.text, "#7");
    assert!(state.open_pr.fetching.is_none());

    let mut rt = runtime(state, true);
    assert!(rt.find(crate::start_ui::START_PAGE_KEY).is_some());
    assert!(rt.find("open-pr-dialog").is_some());
    // No repository was opened before either, so there is none to open the number in.
    rt.update(|s, _| s.submit_open_pull_request());
    rt.frame(1.0 / 60.0);
    assert!(rt.state.open_pr.fetching.is_none());
    let error = text_of_key(&rt, "open-pr-error");
    assert!(error.contains("a number needs a repository"), "{error}");
    assert!(rt.state.workspace.is_none());
    assert!(!rt.state.poll_open_pull_request());

    // `#` opens it from the start page, and so does the palette.
    rt.update(|s, _| s.close_open_pull_request());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("open-pr-dialog").is_none());
    press_key(&mut rt, "#");
    assert!(rt.state.open_pr.open);
    rt.update(|s, _| s.close_open_pull_request());
    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::OpenPullRequest));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("open-pr-dialog").is_some());
}

const JIRA_TEMPLATE: &str = "https://jira.example.com/browse/PROJ-<num>";
const TRACKER_TEMPLATE: &str = "https://tracker.example.com/browse/PROJ-<num>";

/// The stored patterns of the review's repository as (prefix, template, alphanumeric).
fn stored_patterns(rt: &Runtime<AppState>) -> Vec<(String, String, bool)> {
    rt.state
        .workspace
        .as_ref()
        .expect("a workspace")
        .store
        .list_autolinks()
        .unwrap()
        .into_iter()
        .map(|l| (l.key_prefix, l.url_template, l.is_alphanumeric))
        .collect()
}

/// Runs frames until the layout has come to rest: rows that were added, removed or resized
/// move to their place over several frames, and a click has to land where a row ends up.
fn settle(rt: &mut Runtime<AppState>) {
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

/// Scrolls the element keyed `key` into view, clicks it and lets the result settle.
fn click_shown(rt: &mut Runtime<AppState>, key: &str) {
    let target = key.to_string();
    rt.update(|_, tx| tx.scroll_into_view(target));
    settle(rt);
    click(rt, key);
    settle(rt);
}

/// Opens Settings on the issue tracker patterns section through the sidebar.
fn open_patterns_section(rt: &mut Runtime<AppState>) {
    rt.update(|s, _| s.open_settings());
    settle(rt);
    click(rt, "settings-nav-patterns");
    settle(rt);
    assert_eq!(
        rt.state.settings.section,
        crate::settings::SettingsSection::Patterns
    );
}

/// Types into the two inputs of the add and edit form, as the inputs' change handler does.
fn type_pattern(rt: &mut Runtime<AppState>, prefix: &str, template: &str) {
    rt.update(|s, _| {
        s.patterns_ui.prefix = rune::TextEdit::new(prefix);
        s.patterns_ui.template = rune::TextEdit::new(template);
        s.pattern_inputs_changed();
    });
    settle(rt);
}

fn pattern_notice(rt: &Runtime<AppState>) -> (String, bool) {
    let notice = rt.state.patterns_ui.form.notice.clone().expect("a notice");
    (notice.text, notice.is_error)
}

#[test]
fn settings_list_add_edit_and_remove_issue_tracker_patterns() {
    let fx = create_issue_fixture();
    let mut rt = runtime(app_without_cli_theme(&fx, Default::default()), true);
    open_patterns_section(&mut rt);

    // The section: where patterns live, the stored pattern with what it links, no marks.
    assert!(rt.find("settings-patterns-note").is_some());
    let drawn = drawn_text(&rt);
    assert!(
        drawn.contains("Patterns belong to this repository, not to config.toml.")
            && drawn.contains("Save, Cancel and the reset actions do not touch patterns."),
        "{drawn}"
    );
    assert_eq!(text_of_key(&rt, "settings-pattern-0-prefix"), "PROJ-");
    assert_eq!(
        text_of_key(&rt, "settings-pattern-0-template"),
        JIRA_TEMPLATE
    );
    assert_eq!(
        text_of_key(&rt, "settings-pattern-0-detail"),
        "PROJ-123 → https://jira.example.com/browse/PROJ-123"
    );
    assert!(rt.find("settings-pattern-1").is_none());
    assert!(change_marks(&rt).is_empty());
    assert!(rt.find("settings-patterns-notice").is_none());
    assert_eq!(
        text_of_key(&rt, "settings-summary"),
        "0 modified · 0 unsaved"
    );
    assert!(
        rt.find("settings-reset-section-btn").is_none(),
        "nothing to reset in a section outside the draft"
    );

    // An invalid template says what is wrong while it is typed, and Add stores nothing.
    type_pattern(&mut rt, "SRE-", "ftp://ops.example.com/<num>");
    assert_eq!(
        text_of_key(&rt, "settings-pattern-draft-message"),
        "The URL template must be an absolute http or https URL."
    );
    click_shown(&mut rt, "settings-pattern-submit");
    settle(&mut rt);
    assert_eq!(
        pattern_notice(&rt),
        (
            "The URL template must be an absolute http or https URL.".to_string(),
            true
        )
    );
    assert!(
        text_of_key(&rt, "settings-patterns-notice").starts_with("✗ The URL template"),
        "the refusal is shown in the section"
    );
    assert_eq!(stored_patterns(&rt).len(), 1);
    assert_eq!(
        rt.state.patterns_ui.prefix.text, "SRE-",
        "the draft stays for correction"
    );

    // A valid one is stored at once, listed, and the inputs are cleared.
    type_pattern(&mut rt, "SRE-", "https://ops.example.com/t/<num>");
    assert_eq!(text_of_key(&rt, "settings-pattern-draft-message"), "");
    click_shown(&mut rt, "settings-pattern-submit");
    settle(&mut rt);
    assert_eq!(
        pattern_notice(&rt),
        (
            "Added pattern SRE- → https://ops.example.com/t/<num> (numeric).".to_string(),
            false
        )
    );
    assert_eq!(
        stored_patterns(&rt),
        [
            ("PROJ-".to_string(), JIRA_TEMPLATE.to_string(), false),
            (
                "SRE-".to_string(),
                "https://ops.example.com/t/<num>".to_string(),
                false
            ),
        ]
    );
    assert_eq!(text_of_key(&rt, "settings-pattern-1-prefix"), "SRE-");
    assert!(rt.state.patterns_ui.prefix.text.is_empty());
    assert!(rt.state.patterns_ui.template.text.is_empty());
    // Stored, not unsaved: Save has nothing to write and no row is marked.
    assert_eq!(text_of_key(&rt, "settings-save-label"), "Save");
    assert!(!rt.state.settings.is_dirty());
    assert!(change_marks(&rt).is_empty());

    // Edit loads the pattern into the form; storing it moves the review's links at once.
    assert_eq!(
        rt.state
            .external
            .primary_issue
            .as_ref()
            .unwrap()
            .url
            .as_deref(),
        Some("https://jira.example.com/browse/PROJ-1234")
    );
    click_shown(&mut rt, "settings-pattern-0-edit");
    settle(&mut rt);
    assert_eq!(rt.state.patterns_ui.prefix.text, "PROJ-");
    assert_eq!(rt.state.patterns_ui.template.text, JIRA_TEMPLATE);
    let drawn = drawn_text(&rt);
    assert!(
        drawn.contains("Edit pattern PROJ-")
            && drawn.contains("Update Pattern")
            && drawn.contains("Cancel Edit"),
        "{drawn}"
    );
    type_pattern(&mut rt, "PROJ-", TRACKER_TEMPLATE);
    click_shown(&mut rt, "settings-pattern-submit");
    settle(&mut rt);
    assert_eq!(
        stored_patterns(&rt)[0],
        ("PROJ-".to_string(), TRACKER_TEMPLATE.to_string(), false)
    );
    let primary = rt.state.external.primary_issue.clone().unwrap();
    assert_eq!(
        (primary.key.as_str(), primary.url.as_deref()),
        (
            "PROJ-1234",
            Some("https://tracker.example.com/browse/PROJ-1234")
        )
    );

    // The Numeric / Alphanumeric control on a row writes that one value.
    click_shown(&mut rt, "settings-pattern-0/segment1");
    settle(&mut rt);
    assert_eq!(
        stored_patterns(&rt)[0],
        ("PROJ-".to_string(), TRACKER_TEMPLATE.to_string(), true)
    );
    assert_eq!(
        pattern_notice(&rt).0,
        "Pattern PROJ- now matches alphanumeric references."
    );

    // Remove asks first: the first click stores nothing, and Keep takes the question back.
    click_shown(&mut rt, "settings-pattern-0-remove");
    settle(&mut rt);
    assert_eq!(stored_patterns(&rt).len(), 2);
    assert_eq!(
        text_of_key(&rt, "settings-pattern-0-confirm-text"),
        "Remove pattern PROJ- → https://tracker.example.com/browse/PROJ-<num> (alphanumeric)? \
         A removal is stored at once and Cancel does not bring it back."
    );
    assert!(rt.find("settings-pattern-1-confirm").is_none());

    // The answer is not where the click that asked was, nor where Save or Add is: a second
    // click in the same place, or one by habit, removes nothing.
    let asked_at = rt.find("settings-pattern-0-remove").unwrap();
    let answer_at = rt.find("settings-pattern-0-confirm-remove").unwrap();
    let save_at = rt.find("settings-save-btn").unwrap();
    let add_at = rt.find("settings-pattern-submit");
    assert!(
        asked_at.0 - answer_at.0 > 300.0,
        "{asked_at:?} {answer_at:?}"
    );
    for other in [Some(save_at), add_at].into_iter().flatten() {
        assert!(
            (other.0 - answer_at.0).abs() > 40.0 || (other.1 - answer_at.1).abs() > 40.0,
            "{other:?} {answer_at:?}"
        );
        assert!(
            (other.0 - asked_at.0).abs() > 40.0 || (other.1 - asked_at.1).abs() > 40.0,
            "{other:?} {asked_at:?}"
        );
    }
    rt.pointer_down(asked_at.0, asked_at.1);
    rt.pointer_up(asked_at.0, asked_at.1);
    settle(&mut rt);
    assert_eq!(stored_patterns(&rt).len(), 2, "a double click only asks");

    click_shown(&mut rt, "settings-pattern-0-confirm-keep");
    settle(&mut rt);
    assert!(rt.find("settings-pattern-0-confirm").is_none());
    assert_eq!(stored_patterns(&rt).len(), 2);

    // Remove, then Remove Pattern: gone, named in full, and kept in the form for undo.
    click_shown(&mut rt, "settings-pattern-0-remove");
    settle(&mut rt);
    click_shown(&mut rt, "settings-pattern-0-confirm-remove");
    settle(&mut rt);
    assert_eq!(
        stored_patterns(&rt),
        [(
            "SRE-".to_string(),
            "https://ops.example.com/t/<num>".to_string(),
            false
        )]
    );
    assert_eq!(
        pattern_notice(&rt),
        (
            "Removed pattern PROJ- → https://tracker.example.com/browse/PROJ-<num> \
             (alphanumeric). It is kept in the add form: add it again to undo."
                .to_string(),
            false
        )
    );
    assert_ne!(
        rt.state
            .external
            .primary_issue
            .as_ref()
            .and_then(|p| p.url.as_deref()),
        Some("https://tracker.example.com/browse/PROJ-1234"),
        "the review's issue no longer links through the removed pattern"
    );
    assert_eq!(rt.state.patterns_ui.prefix.text, "PROJ-");
    assert_eq!(rt.state.patterns_ui.template.text, TRACKER_TEMPLATE);

    // Undo: Add Pattern stores the removed pattern again, as it was.
    click_shown(&mut rt, "settings-pattern-submit");
    settle(&mut rt);
    assert_eq!(
        stored_patterns(&rt)[0],
        ("PROJ-".to_string(), TRACKER_TEMPLATE.to_string(), true)
    );
    assert_eq!(
        rt.state
            .external
            .primary_issue
            .as_ref()
            .unwrap()
            .url
            .as_deref(),
        Some("https://tracker.example.com/browse/PROJ-1234")
    );

    // A prefix stored in another case: the form says which pattern storing it replaces.
    type_pattern(&mut rt, "sre-", "https://ops.example.com/o/<num>");
    assert_eq!(
        text_of_key(&rt, "settings-pattern-draft-message"),
        "This replaces the stored pattern SRE- → https://ops.example.com/t/<num>."
    );
    click_shown(&mut rt, "settings-pattern-submit");
    settle(&mut rt);
    assert_eq!(stored_patterns(&rt).len(), 2);
    assert_eq!(stored_patterns(&rt)[1].0, "sre-");

    // Clear drops what was typed and stores nothing.
    type_pattern(&mut rt, "TMP-", "https://tmp.example.com/<num>");
    click_shown(&mut rt, "settings-pattern-clear");
    settle(&mut rt);
    assert!(rt.state.patterns_ui.prefix.text.is_empty());
    assert!(rt.state.patterns_ui.form.draft.is_blank());
    assert_eq!(stored_patterns(&rt).len(), 2);

    // A restart shows what was stored.
    let restarted = AppState::from_config(fx.config.clone(), false);
    assert_eq!(
        restarted.external.primary_issue.unwrap().url.as_deref(),
        Some("https://tracker.example.com/browse/PROJ-1234")
    );
}

/// Calls of [`counting_fetch`]: how often the import asked GitHub in
/// `the_import_runs_only_when_its_button_is_pressed`, the only test that uses it.
static IMPORT_REQUESTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

type Fetched = glintdiff_core::error::Result<(
    glintdiff_core::providers::github::GitHubRepoRef,
    Vec<glintdiff_core::autolinks::Autolink>,
)>;

/// Stands in for the request to GitHub: counts the call and answers with two patterns.
fn counting_fetch(remote: &str, _: &glintdiff_core::config::AppConfig) -> Fetched {
    use glintdiff_core::autolinks::Autolink;
    IMPORT_REQUESTS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(remote, "git@github.com:acme/widgets.git");
    Ok((
        glintdiff_core::providers::github::GitHubRepoRef {
            host: "github.com".into(),
            owner: "acme".into(),
            repo: "widgets".into(),
        },
        vec![
            Autolink {
                key_prefix: "PROJ-".into(),
                url_template: TRACKER_TEMPLATE.into(),
                is_alphanumeric: false,
            },
            Autolink {
                key_prefix: "TICKET-".into(),
                url_template: "https://tickets.example.com/t/<num>".into(),
                is_alphanumeric: true,
            },
        ],
    ))
}

/// Stands in for GitHub refusing someone who is not an admin of the repository.
fn refused_fetch(_: &str, _: &glintdiff_core::config::AppConfig) -> Fetched {
    Err(glintdiff_core::error::CoreError::AutolinkImport {
        reason: "reading autolinks needs admin access to acme/widgets on GitHub".into(),
        cli_hint: "ask an admin to run `gh api repos/acme/widgets/autolinks`".into(),
    })
}

/// Waits for the import's background thread and applies its result.
fn finish_import(rt: &mut Runtime<AppState>) {
    for _ in 0..2000 {
        let mut done = false;
        rt.update(|s, _| done = s.poll_pattern_import());
        if done {
            settle(rt);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("the import did not finish");
}

#[test]
fn the_import_runs_only_when_its_button_is_pressed() {
    use std::sync::atomic::Ordering;

    let fx = create_issue_fixture();
    let mut state = app_without_cli_theme(&fx, Default::default());
    state.patterns_ui.fetcher = counting_fetch;
    let mut rt = runtime(state, true);

    // Opening Settings and the section, editing, toggling and polling ask GitHub nothing.
    open_patterns_section(&mut rt);
    type_pattern(&mut rt, "SRE-", "https://ops.example.com/t/<num>");
    click_shown(&mut rt, "settings-pattern-submit");
    settle(&mut rt);
    click_shown(&mut rt, "settings-pattern-0/segment1");
    settle(&mut rt);
    click_shown(&mut rt, "settings-nav-providers");
    click_shown(&mut rt, "settings-nav-patterns");
    settle(&mut rt);
    rt.update(|s, _| assert!(!s.poll_pattern_import()));
    assert_eq!(IMPORT_REQUESTS.load(Ordering::SeqCst), 0);
    assert!(!rt.state.patterns_ui.form.importing);
    assert!(rt.find("settings-patterns-import-btn").is_some());

    // The button starts it in the background: the UI thread only marks it as running.
    click_shown(&mut rt, "settings-patterns-import-btn");
    settle(&mut rt);
    assert!(rt.state.patterns_ui.form.importing);
    assert_eq!(
        text_of_key(&rt, "settings-patterns-importing"),
        "Importing patterns from GitHub…"
    );
    assert!(
        rt.find("settings-patterns-import-btn").is_none(),
        "no second import while one runs"
    );
    rt.update(|s, _| s.start_pattern_import());

    // What GitHub answered is merged, listed, and the review's links follow.
    finish_import(&mut rt);
    assert_eq!(IMPORT_REQUESTS.load(Ordering::SeqCst), 1);
    assert_eq!(
        pattern_notice(&rt),
        (
            "Imported 2 patterns from acme/widgets on GitHub: 1 added, 1 updated, 0 unchanged."
                .to_string(),
            false
        )
    );
    assert_eq!(
        stored_patterns(&rt)
            .into_iter()
            .map(|(prefix, _, _)| prefix)
            .collect::<Vec<_>>(),
        ["PROJ-", "SRE-", "TICKET-"],
        "the pattern added by hand is kept"
    );
    assert_eq!(text_of_key(&rt, "settings-pattern-2-prefix"), "TICKET-");
    assert_eq!(
        rt.state
            .external
            .primary_issue
            .as_ref()
            .unwrap()
            .url
            .as_deref(),
        Some("https://tracker.example.com/browse/PROJ-1234")
    );
    assert!(!rt.state.patterns_ui.form.importing);
    assert!(rt.find("settings-patterns-import-btn").is_some());

    // No admin access: said in plain words in the section, nothing changed.
    let before = stored_patterns(&rt);
    rt.update(|s, _| s.patterns_ui.fetcher = refused_fetch);
    click_shown(&mut rt, "settings-patterns-import-btn");
    finish_import(&mut rt);
    assert_eq!(
        pattern_notice(&rt),
        (
            "Nothing was imported: reading autolinks needs admin access to acme/widgets on \
             GitHub. Patterns can be added here by hand."
                .to_string(),
            true
        )
    );
    assert!(text_of_key(&rt, "settings-patterns-notice").starts_with("✗ Nothing was imported"));
    assert_eq!(stored_patterns(&rt), before);

    // Cancel leaves what was added and imported, and says so.
    click_shown(&mut rt, "settings-cancel-btn");
    settle(&mut rt);
    assert!(!rt.state.settings.open);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(
            "Settings canceled (changes reverted). Issue tracker patterns changed here were \
             already stored and stay."
        )
    );
    assert_eq!(stored_patterns(&rt), before);
}

#[test]
fn an_import_from_a_remote_that_is_not_on_github_is_refused_without_a_request() {
    // No remote at all: refused on the spot, no thread is started.
    let fx = create_fixture();
    let mut rt = runtime(app_without_cli_theme(&fx, Default::default()), true);
    open_patterns_section(&mut rt);
    assert!(rt.find("settings-patterns-empty").is_some());
    click_shown(&mut rt, "settings-patterns-import-btn");
    settle(&mut rt);
    let (text, is_error) = pattern_notice(&rt);
    assert!(is_error);
    assert_eq!(
        text,
        "Nothing was imported: this repository has no Git remote to import autolinks from. \
         Patterns can be added here by hand."
    );
    assert!(!rt.state.patterns_ui.form.importing);
    rt.update(|s, _| assert!(!s.poll_pattern_import()));

    // A remote on another host: the real fetch refuses it before any request is made.
    let out = Command::new("git")
        .args([
            "remote",
            "add",
            "origin",
            "https://gitlab.example.com/acme/widgets.git",
        ])
        .current_dir(&fx.config.repo_path)
        .output()
        .expect("git");
    assert!(out.status.success());
    let mut rt = runtime(app_without_cli_theme(&fx, Default::default()), true);
    open_patterns_section(&mut rt);
    click_shown(&mut rt, "settings-patterns-import-btn");
    finish_import(&mut rt);
    let (text, is_error) = pattern_notice(&rt);
    assert!(is_error);
    assert!(
        text.starts_with("Nothing was imported: the Git remote")
            && text.contains("is not on GitHub")
            && text.ends_with("Patterns can be added here by hand.")
            && !text.contains("glintdiff autolink"),
        "{text}"
    );
    assert!(stored_patterns(&rt).is_empty());

    // Neither attempt changed a pattern, so Cancel has nothing to say about patterns.
    click_shown(&mut rt, "settings-cancel-btn");
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Settings canceled (changes reverted).")
    );
}

#[test]
fn patterns_are_outside_save_cancel_and_the_resets() {
    use glintdiff_core::autolinks::Autolink;
    use glintdiff_core::config::AppConfig;
    use glintdiff_core::settings_changes::{Counts, Section};

    use crate::settings::SettingsSection;

    let fx = create_issue_fixture();
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("glintdiff").join("config.toml");
    let mut state = app_without_cli_theme(&fx, AppConfig::default());
    state.settings.config_path_override = Some(cfg_path.clone());
    let mut rt = runtime(state, true);
    open_patterns_section(&mut rt);

    // One unsaved setting, then a pattern change: only the setting is counted.
    rt.update(|s, _| {
        s.settings.draft.diff.side_by_side_min_cols = 140;
        s.apply_settings_live_preview(true);
    });
    click_shown(&mut rt, "settings-pattern-0/segment1");
    settle(&mut rt);
    assert_eq!(
        stored_patterns(&rt),
        [("PROJ-".to_string(), JIRA_TEMPLATE.to_string(), true)]
    );
    assert_eq!(
        text_of_key(&rt, "settings-summary"),
        "0 modified · 1 unsaved"
    );
    assert_eq!(text_of_key(&rt, "settings-save-label"), "Save (1)");
    assert_eq!(
        rt.state.settings.changes().counts(Section::Patterns),
        Counts::default()
    );
    assert!(rt.find("settings-nav-patterns-unsaved").is_none());
    assert!(rt.find("settings-nav-patterns-modified").is_none());
    assert!(rt.find("settings-nav-diff-unsaved").is_some());

    // Reset Section is not offered here, and does nothing if asked for anyway.
    assert!(rt.find("settings-reset-section-btn").is_none());
    let draft = rt.state.settings.draft.clone();
    rt.update(|s, _| s.reset_settings_section(SettingsSection::Patterns, true));
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Issue tracker patterns are not reset from here; remove them one at a time.")
    );
    assert_eq!(rt.state.settings.draft, draft);
    assert_eq!(stored_patterns(&rt).len(), 1);
    click_shown(&mut rt, "settings-nav-diff");
    settle(&mut rt);
    assert!(rt.find("settings-reset-section-btn").is_some());

    // Reset to Defaults resets the config draft; the patterns are not part of it.
    click_shown(&mut rt, "settings-reset-btn");
    settle(&mut rt);
    assert_eq!(rt.state.settings.draft, AppConfig::default());
    assert_eq!(
        stored_patterns(&rt),
        [("PROJ-".to_string(), JIRA_TEMPLATE.to_string(), true)]
    );

    // Another process changes the patterns while Settings is open: opening the section
    // reads them again.
    rt.state
        .workspace
        .as_ref()
        .unwrap()
        .store
        .upsert_autolink(&Autolink {
            key_prefix: "SRE-".into(),
            url_template: "https://ops.example.com/t/<num>".into(),
            is_alphanumeric: false,
        })
        .unwrap();
    assert_eq!(rt.state.patterns_ui.form.rows().len(), 1, "stale");
    click_shown(&mut rt, "settings-nav-patterns");
    settle(&mut rt);
    assert_eq!(rt.state.patterns_ui.form.rows().len(), 2);
    assert_eq!(text_of_key(&rt, "settings-pattern-1-prefix"), "SRE-");

    // Every search term of the section finds its rows; a prefix finds its own row only.
    for query in ["autolink", "issue", "tracker", "pattern", "jira", "link"] {
        rt.update(|s, _| s.settings.search_query.text = query.to_string());
        settle(&mut rt);
        for key in [
            "settings-pattern-0",
            "settings-pattern-1",
            "settings-pattern-submit",
            "settings-patterns-import",
        ] {
            assert!(rt.find(key).is_some(), "{query}: {key}");
        }
        assert_eq!(text_of_key(&rt, "settings-nav-patterns-badge"), "4");
    }
    rt.update(|s, _| s.settings.search_query.text = "sre-".to_string());
    settle(&mut rt);
    assert!(rt.find("settings-pattern-1").is_some());
    assert!(rt.find("settings-pattern-0").is_none());
    assert!(rt.find("settings-pattern-submit").is_none());
    // No row here has a change state, so "Modified only" shows none of them.
    rt.update(|s, _| {
        s.settings.search_query.text.clear();
        s.settings.modified_only = true;
    });
    settle(&mut rt);
    assert!(rt.find("settings-pattern-0").is_none());
    assert!(rt.find("settings-patterns-note").is_none());
    rt.update(|s, _| s.settings.modified_only = false);

    // Save writes config.toml and nothing about patterns; the patterns stay as they were.
    rt.update(|s, _| {
        s.settings.draft.diff.context_lines = 7;
        assert!(s.save_settings(true));
    });
    let saved = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(saved.contains("context_lines = 7"), "{saved}");
    assert!(
        !saved.contains("PROJ-") && !saved.to_lowercase().contains("autolink"),
        "{saved}"
    );
    assert_eq!(stored_patterns(&rt).len(), 2);

    // Cancel reverts the config draft and leaves a pattern change in place.
    open_patterns_section(&mut rt);
    rt.update(|s, _| {
        s.settings.draft.diff.context_lines = 11;
        s.apply_settings_live_preview(true);
    });
    click_shown(&mut rt, "settings-pattern-0/segment0");
    settle(&mut rt);
    click_shown(&mut rt, "settings-cancel-btn");
    settle(&mut rt);
    assert!(!rt.state.settings.open);
    assert_eq!(rt.state.app_config.diff.context_lines, 7);
    assert_eq!(rt.state.diff_opts.context_lines, 7);
    assert_eq!(
        stored_patterns(&rt)[0],
        ("PROJ-".to_string(), JIRA_TEMPLATE.to_string(), false),
        "the change made before Cancel is still stored"
    );
    assert!(
        rt.state
            .status_message
            .as_deref()
            .unwrap()
            .ends_with("were already stored and stay.")
    );

    // A Cancel with no pattern change says nothing about patterns, and a half-typed pattern
    // is dropped with it.
    open_patterns_section(&mut rt);
    type_pattern(&mut rt, "TMP-", "https://tmp.example.com/<num>");
    click_shown(&mut rt, "settings-cancel-btn");
    settle(&mut rt);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Settings canceled (changes reverted).")
    );
    assert_eq!(stored_patterns(&rt).len(), 2);
    rt.update(|s, _| s.open_settings());
    assert!(rt.state.patterns_ui.form.draft.is_blank());
    assert!(rt.state.patterns_ui.prefix.text.is_empty());
}

const SHAPES_BASE: &str = "pub struct Shape {\n    pub sides: u32,\n}\n\npub fn area(w: u32, h: u32) -> u32 {\n    w * h\n}\n\npub fn perimeter(w: u32, h: u32) -> u32 {\n    2 * (w + h)\n}\n\npub fn legacy_scale(v: u32) -> u32 {\n    v * 2\n}\n";
const SHAPES_BRANCH: &str = "pub struct Shape {\n    pub sides: u32,\n}\n\npub fn area(w: u32, h: u32) -> u32 {\n    w.saturating_mul(h)\n}\n\npub fn perimeter(w: u32, h: u32) -> u32 {\n    2 * (w + h)\n}\n\npub fn diagonal_squared(w: u32, h: u32) -> u32 {\n    w * w + h * h\n}\n";

/// A file the branch does not touch: `first` on line 1, `second` on 5, `third` on 9.
const STABLE: &str = "pub fn first() -> u32 {\n    1\n}\n\npub fn second() -> u32 {\n    2\n}\n\npub fn third() -> u32 {\n    3\n}\n";

/// A branch that modifies `area`, removes `legacy_scale` and adds `diagonal_squared` in
/// `src/shapes.rs`, and adds `src/many.rs` with four hundred functions. `src/stable.rs` is
/// unchanged.
fn create_symbols_fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-b", "main"]);
    std::fs::write(repo.join("src/shapes.rs"), SHAPES_BASE).unwrap();
    std::fs::write(repo.join("src/stable.rs"), STABLE).unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);

    git(&["checkout", "-b", "feat/symbols"]);
    std::fs::write(repo.join("src/shapes.rs"), SHAPES_BRANCH).unwrap();
    let many: String = (0..400)
        .map(|i| format!("pub fn item_{i:03}() -> u32 {{\n    {i}\n}}\n\n"))
        .collect();
    std::fs::write(repo.join("src/many.rs"), many).unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "feat: shapes"]);

    Fixture {
        _dir: dir,
        config: GuiConfig {
            repo_path: repo,
            cli_base: None,
            target: DiffTarget::BranchAndWorkingTree,
            cli_theme: None,
            open_pr: None,
            view: WorkspaceView::Review,
        },
    }
}

/// A runtime showing `path` with the AST Symbols tab open, in Source view when `source`.
fn symbols_runtime(fx: &Fixture, path: &str, source: bool) -> Runtime<AppState> {
    let mut state = AppState::from_config(fx.config.clone(), false);
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::AstSymbols;
    state.open_repo_file(path, source);
    let mut rt = runtime(state, true);
    rt.frame(1.0 / 60.0);
    rt
}

/// Index in the symbol list of the symbol called `name`.
fn symbol_item(rt: &Runtime<AppState>, name: &str) -> usize {
    rt.state
        .symbols
        .items()
        .iter()
        .position(|item| item.name == name)
        .unwrap_or_else(|| panic!("no symbol named {name}"))
}

fn visible_symbol_names(rt: &Runtime<AppState>) -> Vec<String> {
    (0..rt.state.symbols.rows().len())
        .map(|row| rt.state.symbols.item(row).unwrap().name.clone())
        .collect()
}

/// A click on the element keyed `key`, and the frame that shows what it did.
fn click_then_frame(rt: &mut Runtime<AppState>, key: &str) {
    click(rt, key);
    rt.frame(1.0 / 60.0);
}

/// A key through Rune's routing: the focused control's handlers and text fields see it.
fn send_key(rt: &mut Runtime<AppState>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn send_text(rt: &mut Runtime<AppState>, text: &str) {
    send_key(rt, Key::Text(text.into()));
}

fn cursor_line(rt: &Runtime<AppState>) -> Option<(DiffSide, u32)> {
    rt.state
        .active_diff_cursor
        .map(|(side, line, _)| (side, line))
}

#[test]
fn clicking_a_symbol_scrolls_the_code_to_it_in_both_views_and_back_returns() {
    use crate::symbols_ui::SYMBOL_LIST_KEY;

    let fx = create_symbols_fixture();
    let mut rt = symbols_runtime(&fx, "src/shapes.rs", true);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert!(rt.find(SYMBOL_LIST_KEY).is_some());
    assert!(rt.find("inspector-scroll").is_some());
    // The cursor of a file's source starts on its first line.
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 1)));

    // Source view: a click on a row of the outline jumps to the symbol's first line, marks
    // the line, stays in Source view and records where the reader was.
    let diagonal = symbol_item(&rt, "diagonal_squared");
    click_then_frame(&mut rt, &format!("src-ast-sym-{diagonal}"));
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 13)));
    assert_eq!(
        rt.state.highlighted_line,
        Some(("src/shapes.rs".to_string(), 13, DiffSide::New))
    );
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Jumped to src/shapes.rs:13")
    );
    assert!(rt.find("source-line-13").is_some());
    assert!(rt.state.jump_history.can_go_back());
    // The list marks the symbol the reader is now in, and the click gave it the keyboard.
    assert_eq!(
        rt.state.symbols.current_row(DiffSide::New, 13),
        Some(rt.state.symbols.cursor())
    );
    assert_eq!(
        rt.state.symbols.selected().unwrap().name,
        "diagonal_squared"
    );
    assert!(rt.has_focus());
    assert!(rt.state.symbol_list_focused);

    // The list owns its keys: `k` moves the cursor without moving the code, Enter jumps.
    send_text(&mut rt, "k");
    assert_eq!(rt.state.symbols.selected().unwrap().name, "perimeter");
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 13)));
    send_key(&mut rt, Key::Enter);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 9)));
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.symbols.selected().unwrap().name, "area");
    send_text(&mut rt, " ");
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 5)));

    // Back returns through the jumps, in Source view, to where the reader started.
    for expected in [9, 13, 1] {
        rt.update(|s, tx| s.jump_back(Some(tx)));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
        assert_eq!(cursor_line(&rt), Some((DiffSide::New, expected)));
    }
    rt.update(|s, tx| s.jump_forward(Some(tx)));
    rt.frame(1.0 / 60.0);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 13)));

    // A press on a line of the source makes it the reading position: line 6 is in `area`.
    click_then_frame(&mut rt, "source-line-6");
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 6)));
    let area = symbol_item(&rt, "area");
    assert_eq!(
        rt.state
            .symbols
            .current_row(DiffSide::New, 6)
            .map(|row| rt.state.symbols.rows()[row].item),
        Some(area)
    );

    // Diff view: the changed symbols. A removed one goes to its line on the old side.
    rt.update(|s, _| s.open_repo_file("src/shapes.rs", false));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Diff);
    assert_eq!(
        visible_symbol_names(&rt),
        ["area", "diagonal_squared", "legacy_scale"]
    );
    let legacy = symbol_item(&rt, "legacy_scale");
    click_then_frame(&mut rt, &format!("ast-sym-{legacy}"));
    assert_eq!(cursor_line(&rt), Some((DiffSide::Old, 13)));
    let added = symbol_item(&rt, "diagonal_squared");
    click_then_frame(&mut rt, &format!("ast-sym-{added}"));
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 13)));
    rt.update(|s, tx| s.jump_back(Some(tx)));
    rt.frame(1.0 / 60.0);
    assert_eq!(cursor_line(&rt), Some((DiffSide::Old, 13)));
}

#[test]
fn a_click_on_a_symbol_far_down_brings_its_line_into_the_pane() {
    let fx = create_symbols_fixture();
    let mut rt = symbols_runtime(&fx, "src/many.rs", true);
    let (_, pane_y) = rt.find("source-scroll").expect("source pane");

    // `item_300` starts on line 1201 of 1600: far below the pane.
    let item = symbol_item(&rt, "item_300");
    let line_key = "source-line-1201";
    assert!(
        rt.find(line_key).is_none(),
        "line 1201 is far below the pane, and its row is not built"
    );

    // The row is not built until the list is narrowed to it; then a click on it scrolls.
    rt.update(|s, _| s.set_symbol_filter("item_300"));
    rt.frame(1.0 / 60.0);
    click_then_frame(&mut rt, &format!("src-ast-sym-{item}"));
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 1201)));
    let (_, after) = rt.find(line_key).expect("the line is laid out");
    assert!(
        after > 0.0 && after < 820.0,
        "line 1201 is at y={after}, outside the window (pane centre y={pane_y})"
    );
}

#[test]
fn back_returns_to_a_file_that_is_not_in_the_diff_and_an_old_line_to_the_diff() {
    let fx = create_symbols_fixture();
    let mut rt = symbols_runtime(&fx, "src/stable.rs", true);
    assert_eq!(visible_symbol_names(&rt), ["first", "second", "third"]);

    // Two jumps in the outline of an unchanged file.
    click_then_frame(&mut rt, "src-ast-sym-1");
    click_then_frame(&mut rt, "src-ast-sym-2");
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 9)));

    // From a changed file, back opens the unchanged one in Source view at the line left,
    // and leaves no mark of it on the file that was on screen.
    rt.update(|s, _| s.select_file("src/shapes.rs"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Diff);
    rt.update(|s, tx| s.jump_back(Some(tx)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/stable.rs"));
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 5)));
    assert_eq!(rt.state.symbols.path(), Some("src/stable.rs"));
    assert!(rt.find("source-line-5").is_some());

    // An old-side line is not in the Source view. Jump to the removed `legacy_scale` (old
    // line 13), on to `area`, switch to Source view: back goes to the diff.
    rt.update(|s, _| s.select_file("src/shapes.rs"));
    rt.frame(1.0 / 60.0);
    let legacy = symbol_item(&rt, "legacy_scale");
    click_then_frame(&mut rt, &format!("ast-sym-{legacy}"));
    assert_eq!(cursor_line(&rt), Some((DiffSide::Old, 13)));
    let area = symbol_item(&rt, "area");
    click_then_frame(&mut rt, &format!("ast-sym-{area}"));
    rt.update(|s, _| s.open_repo_file("src/shapes.rs", true));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    rt.update(|s, tx| s.jump_back(Some(tx)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Diff);
    assert_eq!(cursor_line(&rt), Some((DiffSide::Old, 13)));
}

#[test]
fn the_symbol_filter_narrows_the_list_and_enter_jumps_to_the_first_match() {
    use crate::symbols_ui::{SYMBOL_FILTER_INPUT_KEY, SYMBOL_LIST_KEY};

    let fx = create_symbols_fixture();
    let mut rt = symbols_runtime(&fx, "src/shapes.rs", true);
    let total = rt.state.symbols.rows().len();
    assert!(rt.find(SYMBOL_FILTER_INPUT_KEY).is_some());
    assert!(rt.find("ast-symbol-count").is_none());

    // With nothing focused `/` is the window's key: the command palette.
    let slash = KeyEvent {
        key: Key::Text("/".into()),
        mods: Mods::default(),
    };
    rt.update(|s, tx| {
        handle_key(s, &slash, tx);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.palette_open);
    rt.update(|s, _| s.palette_open = false);
    rt.frame(1.0 / 60.0);

    // On the list `/` puts the caret in the filter field instead.
    rt.update(|_, tx| tx.focus(SYMBOL_LIST_KEY, true));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.symbol_list_focused);
    send_text(&mut rt, "/");
    assert!(!rt.state.palette_open);
    assert!(rt.state.symbol_filter.focused);

    // Typing narrows the list and leaves the main pane where it was.
    send_text(&mut rt, "per");
    assert_eq!(rt.state.symbol_filter.text, "per");
    assert_eq!(rt.state.symbols.query(), "per");
    assert_eq!(visible_symbol_names(&rt), ["perimeter"]);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 1)));
    assert_eq!(rt.state.highlighted_line, None);
    let perimeter = symbol_item(&rt, "perimeter");
    let area = symbol_item(&rt, "area");
    assert!(rt.find(&format!("src-ast-sym-{perimeter}")).is_some());
    assert!(rt.find(&format!("src-ast-sym-{area}")).is_none());
    assert!(rt.find("ast-symbol-count").is_some());
    assert_eq!(
        rt.state.symbols.match_count_label(),
        Some(format!("1 of {total}"))
    );

    // Enter jumps to the first match. The filter stays and the keyboard goes to the list.
    send_key(&mut rt, Key::Enter);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 9)));
    assert_eq!(rt.state.symbols.query(), "per");
    assert!(!rt.state.symbol_filter.focused);
    assert!(rt.state.symbol_list_focused);

    // On the list, Esc clears the filter.
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.symbols.query(), "");
    assert_eq!(rt.state.symbol_filter.text, "");
    assert_eq!(rt.state.symbols.rows().len(), total);
    assert!(rt.find(&format!("src-ast-sym-{area}")).is_some());

    // The arrows move through the matches while the field has the caret; `j` is typed.
    send_text(&mut rt, "/");
    send_text(&mut rt, "a");
    assert!(rt.state.symbols.rows().len() > 1);
    send_key(&mut rt, Key::Down);
    assert_eq!(rt.state.symbols.cursor(), 1);
    send_key(&mut rt, Key::Up);
    assert_eq!(rt.state.symbols.cursor(), 0);
    send_text(&mut rt, "j");
    assert_eq!(rt.state.symbols.query(), "aj");

    // Esc in the field clears it and returns the keyboard to the list.
    send_key(&mut rt, Key::Escape);
    assert_eq!(rt.state.symbols.query(), "");
    assert_eq!(rt.state.symbol_filter.text, "");
    assert!(!rt.state.symbol_filter.focused);
    assert!(rt.state.symbol_list_focused);

    // A kind prefix keeps the rows of that kind.
    send_text(&mut rt, "/");
    send_text(&mut rt, "fn:");
    assert_eq!(
        visible_symbol_names(&rt),
        ["area", "perimeter", "diagonal_squared"]
    );

    // The clear button empties the filter too.
    click_then_frame(&mut rt, "ast-symbol-filter-clear");
    assert_eq!(rt.state.symbols.query(), "");
    assert_eq!(rt.state.symbol_filter.text, "");

    // The filter is cleared when another file is focused, and kept by the other view of the
    // same file.
    rt.update(|s, _| s.set_symbol_filter("area"));
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.open_repo_file("src/shapes.rs", false));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.symbols.query(), "area");
    assert_eq!(visible_symbol_names(&rt), ["area"]);
    rt.update(|s, _| s.select_file("src/many.rs"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.symbols.query(), "");
    assert_eq!(rt.state.symbol_filter.text, "");
    assert_eq!(rt.state.symbols.rows().len(), 400);
}

/// A C# class whose members are of the kinds that have their own label: a constructor on
/// line 3, a destructor on 4, a property on 5 and a method on 6.
const INVOICE_CS: &str = "namespace Acme.Platform {\n    class Invoice {\n        public Invoice(int id) {}\n        ~Invoice() {}\n        public decimal Total { get; set; }\n        public void Send() {}\n    }\n}\n";

#[test]
fn members_are_indented_under_their_type_and_filter_and_jump_by_their_kind() {
    use crate::symbols_ui::{SYMBOL_LIST_KEY, symbol_row_key};
    use glintdiff_core::symbol_list::SymbolSource;

    let fx = create_symbols_fixture();
    std::fs::write(fx.config.repo_path.join("src/Invoice.cs"), INVOICE_CS).unwrap();
    let mut rt = symbols_runtime(&fx, "src/Invoice.cs", true);
    assert_eq!(
        visible_symbol_names(&rt),
        ["Invoice", "Invoice", "~Invoice", "Total", "Send"]
    );

    // The outline indents the members under their class: each card starts further right and
    // is narrower by the same amount, so its centre moves by half the indentation.
    let card_x = |rt: &Runtime<AppState>, item: usize| {
        let key = format!("{}-card", symbol_row_key(SymbolSource::Outline, item));
        rt.find(&key).unwrap_or_else(|| panic!("no {key}")).0
    };
    let class = card_x(&rt, 0);
    for member in 1..5 {
        let shift = card_x(&rt, member) - class;
        assert!(
            (shift - 6.0).abs() < 0.01,
            "member {member} moved by {shift}"
        );
    }

    // A kind prefix keeps the members of that kind, each named with its class and no longer
    // indented, and Enter jumps to the first.
    rt.update(|_, tx| tx.focus(SYMBOL_LIST_KEY, true));
    rt.frame(1.0 / 60.0);
    for (filter, name, line) in [
        ("prop:", "Total", 5),
        ("dtor:", "~Invoice", 4),
        ("ctor:", "Invoice", 3),
    ] {
        send_text(&mut rt, "/");
        send_text(&mut rt, filter);
        assert_eq!(visible_symbol_names(&rt), [name], "{filter}");
        assert_eq!(rt.state.symbols.qualifier(0).as_deref(), Some("Invoice."));
        let item = rt.state.symbols.rows()[0].item;
        assert!(
            rt.find(&format!(
                "{}-card",
                symbol_row_key(SymbolSource::Outline, item)
            ))
            .is_some()
        );
        assert!((card_x(&rt, item) - class).abs() < 0.01, "{filter}");
        send_key(&mut rt, Key::Enter);
        assert_eq!(cursor_line(&rt), Some((DiffSide::New, line)), "{filter}");
        // Esc on the list clears the filter for the next one.
        send_key(&mut rt, Key::Escape);
        assert_eq!(rt.state.symbols.query(), "");
    }
}

#[test]
fn a_symbol_filter_without_matches_says_so_and_enter_does_nothing() {
    use crate::symbols_ui::SYMBOL_LIST_KEY;

    let fx = create_symbols_fixture();
    let mut rt = symbols_runtime(&fx, "src/shapes.rs", false);
    let before = cursor_line(&rt);
    assert!(rt.find("ast-symbols-empty").is_none());

    rt.update(|_, tx| tx.focus(SYMBOL_LIST_KEY, true));
    rt.frame(1.0 / 60.0);
    send_text(&mut rt, "/");
    send_text(&mut rt, "zzz");
    assert!(rt.state.symbols.rows().is_empty());
    assert_eq!(
        rt.state.symbols.empty_message().as_deref(),
        Some("No symbols match \"zzz\".")
    );
    assert!(rt.find("ast-symbols-empty").is_some());
    assert!(rt.find("ast-sym-0").is_none());

    send_key(&mut rt, Key::Enter);
    assert_eq!(cursor_line(&rt), before);
    assert!(!rt.state.jump_history.can_go_back());
    assert!(rt.state.symbol_filter.focused);

    send_key(&mut rt, Key::Escape);
    assert!(rt.find("ast-symbols-empty").is_none());
    assert!(rt.find("ast-sym-0").is_some());

    // A file without symbols says that instead of showing an empty panel.
    rt.update(|s, _| s.symbols.show_changed("src/shapes.rs", &[]));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.symbols.empty_message().as_deref(),
        Some("No changed AST symbols in this file.")
    );
    assert!(rt.find("ast-symbols-empty").is_some());
}

#[test]
fn a_long_symbol_list_builds_only_the_rows_near_the_viewport() {
    use crate::symbols_ui::SYMBOL_LIST_KEY;

    let fx = create_symbols_fixture();
    let mut rt = symbols_runtime(&fx, "src/many.rs", true);
    assert_eq!(rt.state.symbols.rows().len(), 400);

    let built = |rt: &Runtime<AppState>| {
        rt.elements()
            .iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("src-ast-sym-"))
            })
            .count()
    };
    assert!(rt.find("src-ast-sym-0").is_some());
    assert!(rt.find("src-ast-sym-399").is_none());
    let at_top = built(&rt);
    assert!(at_top > 0 && at_top < 200, "{at_top} of 400 rows built");

    // Moving the cursor to the end brings the last row into view, and builds it.
    rt.update(|_, tx| tx.focus(SYMBOL_LIST_KEY, true));
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.symbols.set_cursor(398));
    send_key(&mut rt, Key::Down);
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.symbols.cursor(), 399);
    assert!(rt.find("src-ast-sym-399").is_some());
    assert!(rt.find("src-ast-sym-0").is_none());
    let at_end = built(&rt);
    assert!(at_end > 0 && at_end < 200, "{at_end} of 400 rows built");
}

// ----- Repository work on the background worker ------------------------------------------

const PRICING: &str = "src/pricing.rs";
const PRICING_TEST: &str = "tests/pricing_test.rs";

/// The state as the window has it: requests return at once and answers are applied later,
/// here by `settle` or `apply_next_answer`.
fn background_state(fx: &Fixture) -> AppState {
    let state = AppState::from_config(fx.config.clone(), false).load_in_background();
    assert_eq!(state.shown_path(), Some(PRICING), "the first file is shown");
    assert!(!state.is_loading(), "startup waited for its answers");
    state
}

fn focused_path(state: &AppState) -> Option<&str> {
    state.focused.as_ref().map(|f| f.stat.path.as_str())
}

/// A fixture whose first file has a diff longer than the window, so the pane scrolls.
fn create_long_diff_fixture() -> Fixture {
    let fx = create_fixture();
    let mut long = String::from("pub fn discount(price: i64, pct: i64) -> i64 {\n");
    for i in 0..400 {
        long.push_str(&format!("    let step_{i} = price + {i};\n"));
    }
    long.push_str("    price\n}\n");
    std::fs::write(fx.config.repo_path.join(PRICING), long).unwrap();
    fx
}

#[test]
fn a_file_that_arrives_after_a_later_selection_is_dropped() {
    let fx = create_fixture();
    let mut state = background_state(&fx);

    // The selection moves at once; the pane keeps what it shows.
    state.select_file(PRICING_TEST);
    assert_eq!(state.selected_path.as_deref(), Some(PRICING_TEST));
    assert_eq!(focused_path(&state), Some(PRICING));
    assert_eq!(
        state.pending_load().map(|l| l.path.as_str()),
        Some(PRICING_TEST)
    );
    assert!(!state.shows_selected_file());
    assert!(state.is_loading());

    // Before that diff arrives the reviewer asks for the source of the first file.
    state.open_repo_file(PRICING, true);
    assert_eq!(state.selected_path.as_deref(), Some(PRICING));
    assert_eq!(state.outstanding_requests(), 2);

    // The first answer is the diff nobody waits for any more: nothing changes.
    assert!(state.apply_next_answer());
    assert_eq!(state.main_view_mode, crate::MainViewMode::Diff);
    assert_eq!(focused_path(&state), Some(PRICING));
    assert_eq!(state.shown_path(), Some(PRICING));
    let pending = state
        .pending_load()
        .expect("the source is still on its way");
    assert_eq!(
        (pending.path.as_str(), pending.view),
        (PRICING, crate::MainViewMode::Source)
    );

    // The second answer is the one that was asked for last.
    assert!(state.apply_next_answer());
    assert_eq!(state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(
        state.source_view.as_ref().map(|sv| sv.path.as_str()),
        Some(PRICING)
    );
    assert!(state.pending_load().is_none());
    assert!(state.shows_selected_file());
    assert!(!state.is_loading());
    // The diff that was dropped never replaced the one in memory.
    assert_eq!(focused_path(&state), Some(PRICING));
}

#[test]
fn switching_files_quickly_ends_on_the_last_file_selected() {
    let fx = create_fixture();
    let mut state = background_state(&fx);

    for _ in 0..6 {
        state.select_adjacent_file(1);
        state.select_adjacent_file(-1);
    }
    state.select_adjacent_file(1);
    assert_eq!(state.selected_path.as_deref(), Some(PRICING_TEST));
    assert_eq!(state.outstanding_requests(), 13);
    // Whatever arrives on the way, the pane never shows a file other than the first one and
    // then the last one selected.
    while state.is_loading() {
        assert!(state.apply_next_answer());
        if state.pending_load().is_some() {
            assert_eq!(focused_path(&state), Some(PRICING));
        }
    }
    assert_eq!(focused_path(&state), Some(PRICING_TEST));
    assert_eq!(state.shown_path(), Some(PRICING_TEST));
    assert!(state.shows_selected_file());
}

#[test]
fn the_pane_keeps_its_rows_and_scroll_position_until_the_answer_arrives() {
    let fx = create_long_diff_fixture();
    let mut rt = runtime(background_state(&fx), true);
    assert!(rt.find(crate::views::LOADING_LABEL_KEY).is_none());

    // Read some way down the long diff.
    rt.update(|_, tx| tx.scroll_to_instant(crate::preview::DIFF_SCROLL_KEY, 0.0, 900.0));
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let scrolled = rt.state.preview.text_scroll_offset();
    assert!(scrolled > 800.0, "the diff scrolled: {scrolled}");
    let rows_before = rt.state.focused.as_ref().unwrap().diff.hunks.len();

    // Ignoring whitespace computes the diff again. Until it is there the pane shows the
    // rows it has, where the reader left them, and says what it is waiting for.
    rt.update(|s, _| s.toggle_whitespace());
    rt.frame(1.0 / 60.0);
    assert!(rt.state.is_loading());
    assert!(rt.find(crate::views::LOADING_LABEL_KEY).is_some());
    assert_eq!(
        rt.state.focused.as_ref().unwrap().diff.hunks.len(),
        rows_before
    );
    assert_eq!(rt.state.preview.text_scroll_offset(), scrolled);

    // The answer replaces the rows; the reading position stays.
    rt.update(|s, _| s.settle());
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.find(crate::views::LOADING_LABEL_KEY).is_none());
    assert!(rt.state.diff_opts.ignore_whitespace);
    assert_eq!(rt.state.preview.text_scroll_offset(), scrolled);

    // Another file: its name is in the label while the long diff stays on screen.
    rt.update(|s, _| s.select_file(PRICING_TEST));
    rt.frame(1.0 / 60.0);
    assert!(rt.find(crate::views::LOADING_LABEL_KEY).is_some());
    assert_eq!(focused_path(&rt.state), Some(PRICING));
    assert_eq!(rt.state.preview.text_scroll_offset(), scrolled);
    rt.update(|s, _| s.settle());
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_path(&rt.state), Some(PRICING_TEST));
    assert!(rt.find(crate::views::LOADING_LABEL_KEY).is_none());
}

// ----- Rows are built for what is in view ------------------------------------------------

const LONG: &str = "src/long.rs";
const WIDE: &str = "src/wide.rs";
/// Lines of `src/long.rs`.
const LONG_LINES: usize = 900;
/// Lines of `src/long.rs` the branch rewrites, and lines whose change is whitespace only.
const LONG_EDITS: [usize; 3] = [100, 450, 800];
const LONG_SPACE_EDITS: [usize; 2] = [250, 600];
/// Lines of `src/wide.rs`, each longer than the pane is wide.
const WIDE_LINES: usize = 240;
/// A file of `HUNKS_LINES` lines with an edit every 40 lines from line 200 on, and four
/// changes of whitespace only above them (lines 40, 80, 120 and 160).
const HUNKS: &str = "src/hunks.rs";
const HUNKS_LINES: usize = 2_000;
const BUNDLE: &str = "src/bundle.js";
/// Characters of each of the two long lines of `src/bundle.js`.
const BUNDLE_LINE_CHARS: usize = 30_000;

/// A repository whose branch changes a few lines far apart in a long file (`src/long.rs`),
/// rewrites a file whose lines are all long enough to wrap (`src/wide.rs`), edits a file with
/// two lines far longer than is drawn of a line (`src/bundle.js`), edits a file in many places
/// (`src/hunks.rs`) and adds `files` small files under `gen/`.
fn create_rows_fixture(files: usize) -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(repo.join("gen")).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let long = |edited: bool| -> String {
        (1..=LONG_LINES)
            .map(|n| {
                if edited && LONG_EDITS.contains(&n) {
                    format!("    let changed_{n} = {n} + 1;\n")
                } else if edited && LONG_SPACE_EDITS.contains(&n) {
                    format!("        let line_{n}  =  {n};\n")
                } else {
                    format!("    let line_{n} = {n};\n")
                }
            })
            .collect()
    };
    let wide = |edited: bool| -> String {
        (1..=WIDE_LINES)
            .map(|n| {
                let word = if edited { "after" } else { "before" };
                // A line takes more rows the further down it is, so no two heights repeat
                // in a pattern an estimate could get right.
                format!("// {n}: {}\n", format!("{word}_{n} ").repeat(30 + n % 40))
            })
            .collect()
    };

    // Line 1 stays as it is, line 2 is a short edit, and line 3, of two-byte characters, is
    // changed only in its last word: far beyond what is drawn of it.
    let bundle = |edited: bool| -> String {
        let (version, tail) = if edited { (2, "after") } else { (1, "prior") };
        format!(
            "{}\nlet version = {version};\n{}{tail}\n",
            "a".repeat(BUNDLE_LINE_CHARS),
            "é".repeat(BUNDLE_LINE_CHARS - 5),
        )
    };

    let hunks = |edited: bool| -> String {
        (1..=HUNKS_LINES)
            .map(|n| match (edited, n % 40 == 0, n < 200) {
                (true, true, true) => format!("        let line_{n}  =  {n};\n"),
                (true, true, false) => format!("    let changed_{n} = {n} + 1;\n"),
                _ => format!("    let line_{n} = {n};\n"),
            })
            .collect()
    };

    git(&["init", "-b", "main"]);
    std::fs::write(repo.join(HUNKS), hunks(false)).unwrap();
    std::fs::write(repo.join(LONG), long(false)).unwrap();
    std::fs::write(repo.join(WIDE), wide(false)).unwrap();
    std::fs::write(repo.join(BUNDLE), bundle(false)).unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);
    git(&["checkout", "-b", "feat/rows"]);
    std::fs::write(repo.join(HUNKS), hunks(true)).unwrap();
    std::fs::write(repo.join(LONG), long(true)).unwrap();
    std::fs::write(repo.join(WIDE), wide(true)).unwrap();
    std::fs::write(repo.join(BUNDLE), bundle(true)).unwrap();
    for i in 0..files {
        std::fs::write(
            repo.join(format!("gen/file_{i:04}.txt")),
            "one\n".repeat(1 + i % 7),
        )
        .unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "-m", "feat: rows"]);

    Fixture {
        _dir: dir,
        config: GuiConfig {
            repo_path: repo,
            cli_base: None,
            target: DiffTarget::BranchAndWorkingTree,
            cli_theme: Some("dark".into()),
            open_pr: None,
            view: WorkspaceView::Review,
        },
    }
}

/// A runtime on the rows fixture with `path` in the pane.
fn rows_runtime(fx: &Fixture, path: &str) -> Runtime<AppState> {
    let mut state = AppState::from_config(fx.config.clone(), false);
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    state.select_file(path);
    let mut rt = runtime(state, true);
    settle_frames(&mut rt);
    rt
}

/// Frames enough for a list to finish mounting the rows around its viewport.
fn settle_frames(rt: &mut Runtime<AppState>) {
    for _ in 0..12 {
        rt.frame(1.0 / 60.0);
    }
}

/// Keys of the elements that are built and whose key starts with `prefix`.
fn built_keys(rt: &Runtime<AppState>, prefix: &str) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.key)
        // A row's key starts with a mark for the file it belongs to.
        .filter(|key| key.starts_with(prefix) || key.contains(&format!("-{prefix}")))
        .collect()
}

/// Top and height on screen of the element keyed `key`, when it is built.
fn span_of_key(rt: &Runtime<AppState>, key: &str) -> Option<(f32, f32)> {
    rt.presented(key).map(|(rect, _)| (rect[1], rect[3]))
}

fn scroll_main_to(rt: &mut Runtime<AppState>, y: f32) {
    rt.update(|s, tx| tx.scroll_to_instant(s.main_scroll_key(), 0.0, y));
    settle_frames(rt);
}

#[test]
fn a_long_diff_builds_only_the_rows_around_the_viewport_in_both_layouts() {
    let fx = create_rows_fixture(0);
    let mut rt = rows_runtime(&fx, LONG);
    // The whole file as context: more than 900 rows in either layout.
    rt.update(|s, _| s.toggle_full_context());
    settle_frames(&mut rt);

    for layout in [DiffLayoutMode::SideBySide, DiffLayoutMode::Unified] {
        rt.update(|s, _| s.diff_layout = layout);
        scroll_main_to(&mut rt, 0.0);
        let rows = rt.state.diff_rows();
        assert_eq!(rows.layout(), layout);
        assert!(rows.len() > LONG_LINES, "{} rows", rows.len());

        // At the top: the first lines are built, the last ones are not, and what is built
        // is a few screens of the file.
        let first = rt.state.diff_line_key(DiffSide::New, 1);
        let last = rt.state.diff_line_key(DiffSide::New, LONG_LINES as u32);
        let built = built_keys(&rt, "diff-row-");
        assert!(built.contains(&first), "{layout:?}: line 1 is built");
        assert!(
            !built.contains(&last),
            "{layout:?}: the last line is not built"
        );
        assert!(
            built.len() > 30 && built.len() < 300,
            "{layout:?}: {} of {} rows built",
            built.len(),
            rows.len()
        );
        assert!(row_is_visible(&rt, crate::preview::DIFF_SCROLL_KEY, &first));

        // At the bottom it is the other way round.
        scroll_main_to(&mut rt, 1.0e7);
        let built = built_keys(&rt, "diff-row-");
        assert!(built.contains(&last), "{layout:?}: the last line is built");
        assert!(
            !built.contains(&first),
            "{layout:?}: line 1 is not built any more"
        );
        assert!(built.len() < 300, "{layout:?}: {} rows built", built.len());
        assert!(row_is_visible(&rt, crate::preview::DIFF_SCROLL_KEY, &last));
    }
}

#[test]
fn the_source_view_the_navigator_and_the_palette_build_what_is_in_view() {
    let fx = create_rows_fixture(400);
    let mut rt = rows_runtime(&fx, LONG);

    // The file navigator: 404 changed files in every mode, a screen or two of rows built.
    assert_eq!(rt.state.entries.len(), 404);
    for mode in [
        crate::NavViewMode::FlatPath,
        crate::NavViewMode::FlatChurn,
        crate::NavViewMode::TriageGroups,
    ] {
        rt.update(|s, _| s.nav_mode = mode);
        settle_frames(&mut rt);
        assert!(rt.state.nav_rows().len() >= 404, "{mode:?}");
        let built = built_keys(&rt, "file-row-").len();
        assert!(
            built > 10 && built < 250,
            "{mode:?}: {built} file rows built"
        );
    }
    rt.update(|s, _| s.nav_mode = crate::NavViewMode::DirectoryTree);
    settle_frames(&mut rt);
    let built = built_keys(&rt, "tree-file-").len();
    assert!(built > 10 && built < 250, "{built} tree rows built");
    assert!(rt.find("tree-dir-gen").is_some());

    // The files in view are the first of the list, and far fewer than the list.
    rt.update(|s, _| s.nav_mode = crate::NavViewMode::FlatPath);
    settle_frames(&mut rt);
    let in_view: Vec<String> = rt
        .state
        .nav_paths_in_view()
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(
        in_view.first().map(String::as_str),
        Some("gen/file_0000.txt")
    );
    assert!(
        in_view.len() > 10 && in_view.len() < 80,
        "{} in view",
        in_view.len()
    );
    for path in &in_view {
        assert!(
            row_is_visible(&rt, "nav-scroll", &format!("file-row-{path}"))
                || rt.find(&format!("file-row-{path}")).is_some(),
            "{path} is reported in view"
        );
    }
    // Scrolled to the end, they are the last of the list.
    rt.update(|_, tx| tx.scroll_to_instant("nav-scroll", 0.0, 1.0e7));
    settle_frames(&mut rt);
    let in_view = rt.state.nav_paths_in_view();
    assert_eq!(in_view.last().copied(), Some(WIDE));
    assert!(!in_view.contains(&"gen/file_0000.txt"));

    // The Source view of the long file.
    rt.update(|s, _| s.open_repo_file(LONG, true));
    settle_frames(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(rt.state.source_lines().len(), LONG_LINES);
    let built = built_keys(&rt, "source-line-");
    assert!(built.contains(&"source-line-1".to_string()));
    assert!(!built.contains(&format!("source-line-{LONG_LINES}")));
    assert!(
        built.len() > 30 && built.len() < 300,
        "{} lines built",
        built.len()
    );
    // The header counts the lines of the file, not the ones that are built.
    assert!(drawn_text(&rt).contains(&format!("{LONG_LINES} lines")));

    // The palette lists every changed file and builds the rows its list shows.
    rt.update(|s, _| s.open_palette());
    settle_frames(&mut rt);
    assert!(rt.state.palette_rows().entries().len() > 404);
    let built = built_keys(&rt, "palette-row-").len();
    assert!(built > 5 && built < 150, "{built} palette rows built");
    // The selection still reaches a row that was not built, and shows it.
    rt.update(|s, tx| {
        s.palette_index = 300;
        tx.scroll_into_view_in(crate::PALETTE_SCROLL_KEY, crate::palette_row_key(300));
    });
    settle_frames(&mut rt);
    assert!(row_is_visible(
        &rt,
        crate::PALETTE_SCROLL_KEY,
        &crate::palette_row_key(300)
    ));
}

#[test]
fn gg_goes_to_the_top_and_another_file_starts_at_its_top() {
    let fx = create_rows_fixture(0);
    let mut state = AppState::from_config(fx.config.clone(), false).load_in_background();
    state.select_file(WIDE);
    state.settle();
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    settle_frames(&mut rt);
    let offset = |rt: &Runtime<AppState>| rt.state.preview.text_scroll_offset();

    // `gg` in the diff, once `Tab` has given the main pane the keyboard: it goes to the top
    // of the pane that has it.
    scroll_main_to(&mut rt, 900.0);
    assert_eq!(offset(&rt), 900.0);
    window_key(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    assert_eq!(offset(&rt), 900.0, "moving the focus scrolls nothing");
    window_key(&mut rt, Key::Text("g".into()), plain());
    assert_eq!(offset(&rt), 900.0, "the first g only arms the chord");
    window_key(&mut rt, Key::Text("g".into()), plain());
    settle_frames(&mut rt);
    assert_eq!(offset(&rt), 0.0);

    // The same diff computed again keeps the reader where they were.
    scroll_main_to(&mut rt, 900.0);
    rt.update(|s, _| s.toggle_whitespace());
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.settle());
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(WIDE));
    assert_eq!(offset(&rt), 900.0);

    // Another file starts at its top, whatever the file before it was scrolled to.
    rt.update(|s, _| s.select_file(LONG));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        offset(&rt),
        900.0,
        "the pane keeps its place while the file loads"
    );
    rt.update(|s, _| s.settle());
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(LONG));
    assert_eq!(offset(&rt), 0.0);

    // So does the source of a file, and `gg` works there too.
    rt.update(|s, _| {
        s.toggle_full_context();
        s.settle();
    });
    scroll_main_to(&mut rt, 2_000.0);
    assert_eq!(offset(&rt), 2_000.0);
    rt.update(|s, _| {
        s.open_repo_file(LONG, true);
        s.settle();
    });
    settle_frames(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(offset(&rt), 0.0);
    scroll_main_to(&mut rt, 3_000.0);
    assert_eq!(offset(&rt), 3_000.0);
    window_key(&mut rt, Key::Text("g".into()), plain());
    window_key(&mut rt, Key::Text("g".into()), plain());
    settle_frames(&mut rt);
    assert_eq!(offset(&rt), 0.0);
}

/// Runs the frame after a jump to the row keyed `key` and the frames in which the rows around
/// the viewport are laid out. The row is in the scroll view keyed `scroll` on the first of
/// them, and where it landed is where it stays: the rows above it are laid out after it, and
/// none of them turning out taller or shorter than it was taken to be moves it. Returns where
/// it landed, as its top and height.
///
/// Its top is compared to half a point, which is one pixel at the scale these tests draw at:
/// the heights of the rows above it are added up as `f32`, and the sum after a row was
/// measured can differ from the one before in its last bits (1/128 pt was seen), while a row
/// whose height was misjudged moves the line by a good part of a line's height.
fn lands_and_stays(rt: &mut Runtime<AppState>, scroll: &str, key: &str, what: &str) -> (f32, f32) {
    rt.frame(1.0 / 60.0);
    assert!(
        row_is_visible(rt, scroll, key),
        "{what}: the row is in the pane on the frame after the jump: {:?}",
        span_of_key(rt, key)
    );
    let landed = span_of_key(rt, key).unwrap();
    for frame in 0..24 {
        rt.frame(1.0 / 60.0);
        let now = span_of_key(rt, key);
        assert!(
            row_is_visible(rt, scroll, key),
            "{what}: frame {frame}: {now:?}"
        );
        let (top, height) = now.unwrap();
        assert!(
            (top - landed.0).abs() < 0.5 && height == landed.1,
            "{what}: frame {frame}: the row landed at {landed:?} and is at {now:?}"
        );
    }
    landed
}

#[test]
fn a_jump_to_a_far_line_lands_on_it_below_lines_that_wrap() {
    use crate::preview::{DIFF_SCROLL_KEY, SOURCE_SCROLL_KEY};

    let fx = create_rows_fixture(0);
    let mut rt = rows_runtime(&fx, LONG);

    let target = 200_u32;
    for layout in [DiffLayoutMode::SideBySide, DiffLayoutMode::Unified] {
        // From another file into the diff of the file whose lines all wrap: every row above
        // the target is several lines tall, and none of them has been measured.
        rt.update(|s, _| {
            s.diff_layout = layout;
            s.select_file(LONG);
        });
        settle_frames(&mut rt);
        rt.update(|s, tx| {
            s.navigate_to_target(WIDE.to_string(), target, DiffSide::New, true, Some(tx))
        });
        let key = rt.state.diff_line_key(DiffSide::New, target);
        let landed = lands_and_stays(&mut rt, DIFF_SCROLL_KEY, &key, &format!("{layout:?}, down"));
        assert_eq!(focused_path(&rt.state), Some(WIDE));
        assert_eq!(cursor_line(&rt), Some((DiffSide::New, target)));
        // It is not one line tall, and the rows above it are tall, so it is far below where
        // one line per row would put it.
        assert!(landed.1 > 40.0, "{layout:?}: the line wraps: {landed:?}");
        assert!(rt.state.preview.text_scroll_offset() > 4_000.0);

        // Back up to a line of the old side, far above. The rows above a line that was
        // scrolled up to are all laid out after it landed: whichever way their heights were
        // misjudged, either this jump or the one down has rows above its line that turn out
        // to be of another height while it is in the pane.
        rt.update(|s, tx| {
            s.navigate_to_target(WIDE.to_string(), 30, DiffSide::Old, true, Some(tx))
        });
        let key = rt.state.diff_line_key(DiffSide::Old, 30);
        lands_and_stays(&mut rt, DIFF_SCROLL_KEY, &key, &format!("{layout:?}, up"));
        assert_eq!(cursor_line(&rt), Some((DiffSide::Old, 30)));

        // And down again through the jump history.
        rt.update(|s, tx| s.jump_back(Some(tx)));
        let key = rt.state.diff_line_key(DiffSide::New, target);
        lands_and_stays(&mut rt, DIFF_SCROLL_KEY, &key, &format!("{layout:?}, back"));
        assert_eq!(cursor_line(&rt), Some((DiffSide::New, target)));
    }

    // The Source view of that file, down and up.
    rt.update(|s, _| s.open_repo_file(WIDE, true));
    settle_frames(&mut rt);
    assert_eq!(rt.state.preview.text_scroll_offset(), 0.0);
    rt.update(|s, tx| s.navigate_to_target(WIDE.to_string(), 230, DiffSide::New, true, Some(tx)));
    lands_and_stays(
        &mut rt,
        SOURCE_SCROLL_KEY,
        "source-line-230",
        "Source, down",
    );
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert!(
        rt.find("source-line-1").is_none(),
        "the top of the file is not built"
    );
    rt.update(|s, tx| s.navigate_to_target(WIDE.to_string(), 40, DiffSide::New, true, Some(tx)));
    lands_and_stays(&mut rt, SOURCE_SCROLL_KEY, "source-line-40", "Source, up");
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
}

#[test]
fn scrolling_through_rows_of_mixed_height_moves_by_what_the_wheel_asked() {
    let fx = create_rows_fixture(0);
    let mut rt = rows_runtime(&fx, WIDE);
    rt.update(|s, _| s.diff_layout = DiffLayoutMode::Unified);
    settle_frames(&mut rt);
    let (x, y) = rt.find(crate::preview::DIFF_SCROLL_KEY).expect("diff pane");
    let pos = |rt: &Runtime<AppState>| rt.state.preview.text_scroll_pos();
    // Where the scroll bar's thumb starts, as a part of its track.
    let thumb = |rt: &Runtime<AppState>| {
        let p = pos(rt);
        p.offset[1] / (p.max[1] + p.viewport[1])
    };

    // Every row is several lines tall, each a different number of them, so the height the
    // list has before a row is laid out is an estimate all the way down.
    let step = 90.0;
    let (mut offset, mut at) = (pos(&rt).offset[1], thumb(&rt));
    let (mut steps, mut furthest_back) = (0, 0.0_f32);
    while pos(&rt).offset[1] + 1.0 < pos(&rt).max[1] && steps < 2_000 {
        rt.wheel(x, y, -step);
        rt.frame(1.0 / 60.0);
        steps += 1;
        let now = pos(&rt);
        let moved = now.offset[1] - offset;
        // The content moves by what the wheel asked: never back, never further.
        assert!(
            moved > 0.0 && moved <= step + 0.5,
            "step {steps}: moved {moved} from {offset}"
        );
        // The thumb moves down with it, a little at a time: at most a hair back when rows
        // turn out taller than estimated, never a jump either way.
        let thumb_now = thumb(&rt);
        furthest_back = furthest_back.max(at - thumb_now);
        assert!(
            thumb_now >= at - 0.001 && thumb_now - at < 0.02,
            "step {steps}: the thumb went from {at} to {thumb_now}"
        );
        (offset, at) = (now.offset[1], thumb_now);
    }
    assert!(
        furthest_back < 0.001,
        "the thumb went back by {furthest_back}"
    );
    assert!(steps > 100, "the file is many screens long: {steps} steps");
    assert!(steps < 2_000, "the end was reached");
    let last = rt.state.diff_line_key(DiffSide::New, WIDE_LINES as u32);
    assert!(row_is_visible(&rt, crate::preview::DIFF_SCROLL_KEY, &last));
}

#[test]
fn comments_show_above_the_hunks_and_under_their_line_in_both_layouts() {
    let fx = create_rows_fixture(0);
    let mut state = AppState::from_config(fx.config.clone(), false);
    let ws = state.workspace.as_ref().unwrap();
    let mut ids = Vec::new();
    for (anchor_kind, side, line, body) in [
        (AnchorKind::File, DiffSide::New, None, "about the file"),
        (AnchorKind::Line, DiffSide::New, Some(800), "on new 800"),
        (AnchorKind::Line, DiffSide::Old, Some(800), "on old 800"),
        (AnchorKind::Line, DiffSide::New, Some(100), "on new 100"),
    ] {
        ids.push(
            ws.store
                .add_comment(&NewComment {
                    session_id: ws.session.id,
                    path: Some(LONG.into()),
                    anchor_kind,
                    side,
                    start_line: line,
                    end_line: line,
                    hunk_hash: None,
                    label: "change".into(),
                    blocking: false,
                    body: body.into(),
                    snippet: None,
                })
                .unwrap()
                .id,
        );
    }
    state.refresh_entries();
    state.select_file(LONG);
    let mut rt = runtime(state, true);
    settle_frames(&mut rt);
    let card = |index: usize| format!("inline-comment-{}", ids[index]);

    for layout in [DiffLayoutMode::SideBySide, DiffLayoutMode::Unified] {
        rt.update(|s, _| s.diff_layout = layout);
        scroll_main_to(&mut rt, 0.0);
        // The file comment is the first thing in the pane; the comment on line 100 is
        // directly under its line.
        let (pane, _) = rt.presented(crate::preview::DIFF_SCROLL_KEY).unwrap();
        let (top, _) = span_of_key(&rt, &card(0)).expect("the file comment is built");
        assert!(
            (top - pane[1] - 10.0).abs() < 0.5,
            "{layout:?}: {top} in {pane:?}, offset {}",
            rt.state.preview.text_scroll_offset()
        );
        let line = rt.state.diff_line_key(DiffSide::New, 100);
        let (line_top, line_height) = span_of_key(&rt, &line).expect("line 100 is built");
        let (card_top, card_height) = span_of_key(&rt, &card(3)).expect("its comment is built");
        assert!(
            (card_top - (line_top + line_height)).abs() < 0.5,
            "{layout:?}"
        );
        assert!(card_height > 30.0);
        // The comments of the last hunk are below the pane.
        assert!(
            !row_is_visible(&rt, crate::preview::DIFF_SCROLL_KEY, &card(1)),
            "{layout:?}"
        );

        // A jump to line 800 brings both of its comments, the old side's and the new
        // side's, in the order they were written.
        rt.update(|s, tx| {
            s.navigate_to_target(LONG.to_string(), 800, DiffSide::New, true, Some(tx))
        });
        settle_frames(&mut rt);
        let line = rt.state.diff_line_key(DiffSide::New, 800);
        let (line_top, line_height) = span_of_key(&rt, &line).expect("line 800 is built");
        let (first_top, first_height) = span_of_key(&rt, &card(1)).expect("new 800");
        let (second_top, _) = span_of_key(&rt, &card(2)).expect("old 800");
        match layout {
            // One row shows old and new line 800.
            DiffLayoutMode::SideBySide => {
                assert_eq!(line, rt.state.diff_line_key(DiffSide::Old, 800));
                assert!((first_top - (line_top + line_height)).abs() < 0.5);
                assert!((second_top - (first_top + first_height)).abs() < 0.5);
            }
            // The deleted line comes first, with its comment; then the added line and its.
            DiffLayoutMode::Unified => {
                let old = rt.state.diff_line_key(DiffSide::Old, 800);
                let (old_top, old_height) = span_of_key(&rt, &old).expect("old 800 is built");
                assert!((second_top - (old_top + old_height)).abs() < 0.5);
                assert!((first_top - (line_top + line_height)).abs() < 0.5);
                assert!(old_top < line_top);
            }
        }
        assert!(
            !row_is_visible(&rt, crate::preview::DIFF_SCROLL_KEY, &card(0)),
            "{layout:?}: the file comment is out of view"
        );
    }

    // Resolving a comment acts on that comment.
    click_then_frame(&mut rt, &format!("resolve-btn-{}", ids[1]));
    let state_of = |rt: &Runtime<AppState>, index: usize| {
        let focused = rt.state.focused.as_ref().unwrap();
        focused
            .comments
            .iter()
            .find(|c| c.id == ids[index])
            .map(|c| c.state)
    };
    assert_eq!(
        state_of(&rt, 1),
        Some(glintdiff_core::store::CommentState::Resolved)
    );
    assert_eq!(
        state_of(&rt, 2),
        Some(glintdiff_core::store::CommentState::Open)
    );
}

/// Stores a comment on `path` as a whole, the way the composer does for a file without lines.
fn store_file_comment(state: &AppState, path: &str, body: &str) -> i64 {
    let ws = state.workspace.as_ref().unwrap();
    ws.store
        .add_comment(&NewComment {
            session_id: ws.session.id,
            path: Some(path.into()),
            anchor_kind: AnchorKind::File,
            side: DiffSide::New,
            start_line: None,
            end_line: None,
            hunk_hash: None,
            label: "change".into(),
            blocking: false,
            body: body.into(),
            snippet: None,
        })
        .unwrap()
        .id
}

/// The state of comment `id` of the file in the pane.
fn shown_comment_state(
    rt: &Runtime<AppState>,
    id: i64,
) -> Option<glintdiff_core::store::CommentState> {
    let focused = rt.state.focused.as_ref()?;
    focused
        .comments
        .iter()
        .find(|c| c.id == id)
        .map(|c| c.state)
}

/// The rectangle of the first text element that starts with `start`.
fn rect_of_text_starting(rt: &Runtime<AppState>, start: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.starts_with(start)))
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("no text starting with {start:?}"))
}

/// How many elements keyed `key` are built.
fn count_of_key(rt: &Runtime<AppState>, key: &str) -> usize {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting && e.key.as_deref() == Some(key))
        .count()
}

#[test]
fn a_binary_file_shows_its_comments_under_the_notice() {
    use glintdiff_core::store::CommentState;

    const BINARY: &str = "assets/broken.png";
    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = false;
    let first = store_file_comment(&state, BINARY, "Is this file meant to be here?");
    let second = store_file_comment(&state, BINARY, "It does not decode.");
    // A comment on another file is not this file's.
    let other = store_file_comment(&state, "assets/new.png", "About the new image.");
    // What an earlier version of the terminal UI stored for such a file: line 1.
    let on_line_1 = {
        let ws = state.workspace.as_ref().unwrap();
        ws.store
            .add_comment(&NewComment {
                session_id: ws.session.id,
                path: Some(BINARY.into()),
                anchor_kind: AnchorKind::Line,
                side: DiffSide::New,
                start_line: Some(1),
                end_line: Some(1),
                hunk_hash: None,
                label: "nit".into(),
                blocking: false,
                body: "Stored on line 1.".into(),
                snippet: None,
            })
            .unwrap()
            .id
    };
    // An agent answers the first one and marks it addressed; it never resolves it.
    {
        let ws = state.workspace.as_ref().unwrap();
        ws.store
            .add_reply(
                first,
                glintdiff_core::store::AuthorKind::Agent,
                "assistant",
                "Removed in the next commit.",
            )
            .unwrap();
        ws.store.mark_comment_addressed(first).unwrap();
        // Addressed, its card would start folded: opened, it shows its reply.
        ws.store.set_comment_collapsed(first, Some(false)).unwrap();
    }
    state.refresh_entries();
    state.select_file(BINARY);
    assert!(!state.preview.active, "nothing to preview in this file");
    let mut rt = window_runtime(state);
    settle_frames(&mut rt);
    let card = |id: i64| format!("inline-comment-{id}");

    // Both comments are under the notice, in the order they were written, once each.
    let (notice_top, notice_height) = {
        let rect = rect_of_text_starting(&rt, "Binary file (");
        (rect[1], rect[3])
    };
    let (first_top, first_height) = span_of_key(&rt, &card(first)).expect("the first comment");
    let (second_top, _) = span_of_key(&rt, &card(second)).expect("the second comment");
    assert!(first_top >= notice_top + notice_height, "under the notice");
    assert!(second_top >= first_top + first_height, "in order");
    assert_eq!(count_of_key(&rt, &card(first)), 1);
    assert_eq!(count_of_key(&rt, &card(second)), 1);
    assert_eq!(count_of_key(&rt, &card(other)), 0);
    let (line_1_top, _) = span_of_key(&rt, &card(on_line_1)).expect("the comment on line 1");
    assert!(line_1_top > second_top, "after the others");
    assert_eq!(count_of_key(&rt, &card(on_line_1)), 1);
    let screen = drawn_text(&rt);
    assert!(screen.contains("(addressed)"), "{screen}");
    // The reply's author, and under it the reply's body.
    assert!(
        screen.contains("↳ assistant (agent)\n· just now\nRemoved in the next commit."),
        "{screen}"
    );

    // Resolving and reopening act on the comment whose card was pressed.
    click_then_frame(&mut rt, &format!("resolve-btn-{second}"));
    settle_frames(&mut rt);
    assert_eq!(
        shown_comment_state(&rt, second),
        Some(CommentState::Resolved)
    );
    assert_eq!(
        shown_comment_state(&rt, first),
        Some(CommentState::Addressed)
    );
    click_then_frame(&mut rt, &format!("resolve-btn-{first}"));
    settle_frames(&mut rt);
    assert_eq!(
        shown_comment_state(&rt, first),
        Some(CommentState::Resolved)
    );
    click_then_frame(&mut rt, &format!("reopen-btn-{second}"));
    settle_frames(&mut rt);
    assert_eq!(shown_comment_state(&rt, second), Some(CommentState::Open));
    assert_eq!(
        shown_comment_state(&rt, first),
        Some(CommentState::Resolved)
    );

    // `c` opens the composer for the file: there is no line to anchor a comment to.
    window_key(&mut rt, Key::Text("c".into()), plain());
    assert!(rt.state.composer_open);
    rt.update(|s, _| {
        assert_eq!(s.composer_line, None);
        s.composer_body.text = "And a third.".to_string();
        s.submit_composer();
    });
    settle_frames(&mut rt);
    let third = rt
        .state
        .all_comments
        .iter()
        .find(|c| c.body == "And a third.")
        .map(|c| (c.id, c.anchor_kind, c.path.clone()))
        .expect("the comment is stored");
    assert_eq!(third.1, AnchorKind::File);
    assert_eq!(third.2.as_deref(), Some(BINARY));
    let (third_top, _) = span_of_key(&rt, &card(third.0)).expect("the new comment is shown");
    // In the order the store lists them: those about the file, then those on a line.
    let (second_top, _) = span_of_key(&rt, &card(second)).expect("the second comment");
    let (line_1_top, _) = span_of_key(&rt, &card(on_line_1)).expect("the comment on line 1");
    assert!(second_top < third_top && third_top < line_1_top);
    // So does the button in the header.
    click_then_frame(&mut rt, "btn-file-comment");
    assert!(rt.state.composer_open);
    rt.update(|s, _| s.composer_open = false);
    settle_frames(&mut rt);

    // Coming from a file whose rows are a list at the top of the pane, the comments are
    // under the notice in the first frame: they do not slide down from where that list was.
    rt.update(|s, _| s.select_file("src/pricing.rs"));
    settle_frames(&mut rt);
    assert!(!rt.state.diff_rows().is_empty());
    rt.update(|s, _| s.select_file(BINARY));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.diff_rows().is_empty());
    let notice = rect_of_text_starting(&rt, "Binary file (");
    let (top, _) = span_of_key(&rt, &card(first)).expect("the first comment");
    assert!(top >= notice[1] + notice[3], "{top} under {notice:?}");
}

#[test]
fn a_note_on_the_hunk_of_a_deleted_file_is_on_a_line_of_the_old_side() {
    const GONE: &str = "src/pricing.rs";
    let fx = create_fixture();
    std::fs::remove_file(fx.config.repo_path.join(GONE)).unwrap();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = false;
    state.select_file(GONE);
    // The new side of the hunk has no line: line 1 there is a line no row shows.
    let hunk = state.focused.as_ref().unwrap().diff.hunks[0].clone();
    assert_eq!((hunk.new_start, hunk.new_count), (0, 0));
    let mut rt = window_runtime(state);
    settle_frames(&mut rt);

    // The button in the file header and the one on the hunk's header both say where the
    // comment goes: the first line the hunk shows.
    for button in ["btn-file-comment", "hunk-comment-0"] {
        click_then_frame(&mut rt, button);
        assert!(rt.state.composer_open, "{button}");
        assert_eq!(
            (rt.state.composer_side, rt.state.composer_line),
            (DiffSide::Old, Some(1)),
            "{button}"
        );
        rt.update(|s, _| s.composer_open = false);
        settle_frames(&mut rt);
    }
    click_then_frame(&mut rt, "hunk-comment-0");
    rt.update(|s, _| {
        s.composer_body.text = "Why is this gone?".to_string();
        s.submit_composer();
    });
    settle_frames(&mut rt);
    let stored = rt
        .state
        .all_comments
        .iter()
        .find(|c| c.body == "Why is this gone?")
        .map(|c| (c.id, c.anchor_kind, c.side, c.start_line))
        .expect("the comment is stored");
    assert_eq!(
        (stored.1, stored.2, stored.3),
        (AnchorKind::Line, DiffSide::Old, Some(1))
    );
    // It is in the diff, where a comment on line 1 of the new side would have no row.
    assert_eq!(
        count_of_key(&rt, &format!("inline-comment-{}", stored.0)),
        1
    );
}

#[test]
fn a_truncated_file_shows_its_comments_under_the_notice_until_it_is_loaded_whole() {
    const BIG: &str = "big.txt";
    let fx = create_fixture();
    let big: String = (0..30_000)
        .map(|i| format!("line {i:05} {}\n", "x".repeat(70)))
        .collect();
    assert!(big.len() > glintdiff_core::MAX_FILE_BYTES);
    std::fs::write(fx.config.repo_path.join(BIG), big).unwrap();

    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = false;
    let on_file = store_file_comment(&state, BIG, "Should this be in the repository?");
    // A comment an earlier version stored on line 1 of a file it showed no line of.
    let on_line = {
        let ws = state.workspace.as_ref().unwrap();
        ws.store
            .add_comment(&NewComment {
                session_id: ws.session.id,
                path: Some(BIG.into()),
                anchor_kind: AnchorKind::Line,
                side: DiffSide::New,
                start_line: Some(1),
                end_line: Some(1),
                hunk_hash: None,
                label: "nit".into(),
                blocking: false,
                body: "Generated?".into(),
                snippet: None,
            })
            .unwrap()
            .id
    };
    state.refresh_entries();
    state.select_file(BIG);
    let mut rt = window_runtime(state);
    settle_frames(&mut rt);
    let card = |id: i64| format!("inline-comment-{id}");

    // Both are listed under the notice, whatever they are anchored to.
    let notice = rect_of_text_starting(&rt, "Large file not loaded");
    let (file_top, file_height) = span_of_key(&rt, &card(on_file)).expect("the file comment");
    let (line_top, _) = span_of_key(&rt, &card(on_line)).expect("the comment on line 1");
    assert!(file_top >= notice[1] + notice[3], "under the notice");
    assert!(line_top >= file_top + file_height);
    assert_eq!(count_of_key(&rt, &card(on_file)), 1);
    assert_eq!(count_of_key(&rt, &card(on_line)), 1);

    // A comment written here is about the file.
    window_key(&mut rt, Key::Text("c".into()), plain());
    rt.update(|s, _| {
        assert!(s.composer_open);
        assert_eq!(s.composer_line, None);
        s.composer_open = false;
    });
    settle_frames(&mut rt);

    // Loaded whole, the file has lines: its file comment is above them and the other one
    // under line 1, each still shown once.
    click_then_frame(&mut rt, "btn-load-anyway");
    settle_frames(&mut rt);
    assert!(!rt.state.focused.as_ref().unwrap().has_no_lines());
    let (file_top, _) = span_of_key(&rt, &card(on_file)).expect("the file comment");
    let first_line = rt.state.diff_line_key(DiffSide::New, 1);
    let (first_line_top, first_line_height) = span_of_key(&rt, &first_line).expect("line 1");
    let (line_top, _) = span_of_key(&rt, &card(on_line)).expect("the comment on line 1");
    assert!(file_top < first_line_top);
    assert!((line_top - (first_line_top + first_line_height)).abs() < 0.5);
    assert_eq!(count_of_key(&rt, &card(on_file)), 1);
    assert_eq!(count_of_key(&rt, &card(on_line)), 1);
}

// ----- "Load anyway" holds for the file -----------------------------------------------------

/// A file over the load limit the branch changes in many places.
const LARGE: &str = "big.txt";
/// Another one, changed in one line.
const OTHER_LARGE: &str = "other.txt";
/// A file over the load limit the branch does not touch.
const UNTOUCHED_LARGE: &str = "untouched.txt";
/// The lines of [`LARGE`] the branch rewrites: one every 500 lines.
const LARGE_EDITS: std::ops::RangeInclusive<usize> = 100..=40_100;

/// The text of a file over the load limit: numbered lines, with `mark` written into the lines
/// `changed` names.
fn large_file_text(mark: &str, changed: impl Fn(usize) -> bool) -> String {
    let lines = glintdiff_core::MAX_FILE_BYTES / 40 + 2_000;
    let mut text = String::with_capacity(lines * 42);
    for n in 1..=lines {
        if changed(n) {
            text.push_str(&format!("line {n:07} {mark}\n"));
        } else {
            text.push_str(&format!("line {n:07} of a file over the load limit\n"));
        }
    }
    assert!(text.len() > glintdiff_core::MAX_FILE_BYTES);
    text
}

fn large_file_edited(mark: &str) -> String {
    large_file_text(mark, |n| LARGE_EDITS.contains(&n) && n % 500 == 100)
}

/// The fixture of [`create_fixture`] with three files over the load limit on `main`, two of
/// which the branch changes: [`LARGE`] in many places, [`OTHER_LARGE`] in one line.
fn create_large_file_fixture() -> Fixture {
    let fx = create_fixture();
    let repo = &fx.config.repo_path;
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let unchanged = large_file_text("", |_| false);
    git(&["checkout", "main"]);
    for path in [LARGE, OTHER_LARGE, UNTOUCHED_LARGE] {
        std::fs::write(repo.join(path), &unchanged).unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "-m", "large files"]);
    git(&["checkout", "feat/safe-discount"]);
    git(&["rebase", "main"]);
    std::fs::write(repo.join(LARGE), large_file_edited("changed on the branch")).unwrap();
    std::fs::write(
        repo.join(OTHER_LARGE),
        large_file_text("changed", |n| n == 7),
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "feat: change the large files"]);
    fx
}

/// Whether the file in the main pane is cut off at the load limit.
fn shown_cut_off(state: &AppState) -> bool {
    match state.main_view_mode {
        crate::MainViewMode::Diff => state.focused.as_ref().is_some_and(|f| f.diff.truncated),
        crate::MainViewMode::Source => state
            .source_view
            .as_ref()
            .is_some_and(|sv| sv.blob.truncated),
    }
}

/// Puts the cursor of the main pane on the first of `lines` (of the new side) that the pane
/// shows, without scrolling, and returns that line.
fn cursor_on_a_line_in_view(
    rt: &mut Runtime<AppState>,
    mut lines: impl Iterator<Item = u32>,
) -> u32 {
    let scroll = rt.state.main_scroll_key();
    let key = |state: &AppState, line: u32| match state.main_view_mode {
        crate::MainViewMode::Diff => state.diff_line_key(DiffSide::New, line),
        crate::MainViewMode::Source => state.source_line_key(line),
    };
    let line = lines
        .find(|line| row_is_visible(rt, scroll, &key(&rt.state, *line)))
        .expect("a line in view");
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, line, None)));
    rest(rt);
    line
}

/// The large-file fixture with [`LARGE`] in the diff pane, cut off.
fn large_file_state(fx: &Fixture) -> AppState {
    let mut state = AppState::from_config(fx.config.clone(), false);
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    state.inspector_open = false;
    state.select_file(LARGE);
    assert_eq!(state.shown_path(), Some(LARGE));
    assert!(shown_cut_off(&state));
    state
}

#[test]
fn load_anyway_holds_through_a_comment_a_mark_and_a_reload_on_the_readers_row() {
    let fx = create_large_file_fixture();
    for layout in [DiffLayoutMode::SideBySide, DiffLayoutMode::Unified] {
        let mut state = large_file_state(&fx);
        state.diff_layout = layout;
        state.focus = FocusPane::Diff;
        let mut rt = window_runtime(state);
        rt.poll = Some(crate::poll_state);
        rest(&mut rt);

        // The button under the notice loads the file whole.
        click_then_frame(&mut rt, "btn-load-anyway");
        rest(&mut rt);
        assert!(!shown_cut_off(&rt.state), "{layout:?}");
        assert!(rt.find("btn-load-anyway").is_none(), "{layout:?}");
        let hunks = rt.state.focused.as_ref().unwrap().diff.hunks.len();
        assert_eq!(hunks, 81);

        // Some way down, with the cursor on a line in view.
        scroll_main_to(&mut rt, 6_000.0);
        let offset = main_offset(&rt);
        assert!(offset > 5_000.0, "{layout:?}: the diff scrolled: {offset}");
        let edited = LARGE_EDITS.step_by(500).map(|line| line as u32);
        let line = cursor_on_a_line_in_view(&mut rt, edited);
        assert_eq!(main_offset(&rt), offset, "{layout:?}");
        let cursor = (DiffSide::New, line);
        assert_eq!(cursor_line(&rt), Some(cursor));

        let same_place = |rt: &mut Runtime<AppState>, what: &str| {
            rest(rt);
            assert!(!shown_cut_off(&rt.state), "{layout:?}: {what}");
            assert!(rt.find("btn-load-anyway").is_none(), "{layout:?}: {what}");
            assert_eq!(
                rt.state.focused.as_ref().unwrap().diff.hunks.len(),
                hunks,
                "{layout:?}: {what}"
            );
            assert_eq!(main_offset(rt), offset, "{layout:?}: {what}");
            assert_eq!(cursor_line(rt), Some(cursor), "{layout:?}: {what}");
        };

        // A comment on a line of the last hunk, below what is in view.
        rt.update(|s, _| {
            s.open_composer(Some(40_100), Some(hunks - 1));
            assert!(s.composer_open);
            s.composer_body.text = "Why here?".to_string();
            s.submit_composer();
        });
        same_place(&mut rt, "a comment");
        let comment = rt.state.all_comments[0].id;
        assert_eq!(rt.state.all_comments[0].anchor_kind, AnchorKind::Line);

        rt.update(|s, _| s.resolve_comment(comment));
        same_place(&mut rt, "resolving the comment");
        rt.update(|s, _| s.reopen_comment(comment));
        same_place(&mut rt, "reopening the comment");

        rt.update(|s, _| s.toggle_hunk_reviewed(hunks - 1));
        same_place(&mut rt, "marking a hunk");
        rt.update(|s, _| s.toggle_focused_file_reviewed());
        same_place(&mut rt, "marking the file");
        rt.update(|s, _| s.toggle_focused_file_reviewed());
        same_place(&mut rt, "unmarking the file");

        rt.update(|s, _| s.reload_repo());
        same_place(&mut rt, "r");

        // Something changed on disk: the banner, and the reload the reviewer asks for.
        std::fs::write(
            fx.config.repo_path.join("tests/pricing_test.rs"),
            format!("// {layout:?}\n"),
        )
        .unwrap();
        rt.update(|s, _| s.dirty_banner = true);
        rest(&mut rt);
        assert!(rt.find("dirty-banner").is_some());
        rt.update(|s, _| s.reload_repo());
        rest(&mut rt);
        assert!(rt.find("dirty-banner").is_none());
        same_place(&mut rt, "the reload the watcher prompted");

        // The comment is under its line, as in any file that has lines: it is not listed
        // under a notice.
        let line = rt.state.diff_line_key(DiffSide::New, 40_100);
        rt.update(|_, tx| tx.scroll_into_view(line.clone()));
        rest(&mut rt);
        let card = format!("inline-comment-{comment}");
        let (line_top, line_height) = span_of_key(&rt, &line).expect("the line");
        let (card_top, _) = span_of_key(&rt, &card).expect("its comment");
        assert!(
            (card_top - (line_top + line_height)).abs() < 0.5,
            "{layout:?}"
        );
        assert_eq!(count_of_key(&rt, &card), 1);

        // Start over for the other layout.
        rt.update(|s, _| {
            let ws = s.workspace.as_ref().unwrap();
            ws.store.delete_comment(comment).unwrap();
        });
    }
}

#[test]
fn load_anyway_holds_whatever_loads_the_file_again() {
    let fx = create_large_file_fixture();
    let mut state = large_file_state(&fx);
    state.load_whole(LARGE, crate::MainViewMode::Diff);
    assert!(!shown_cut_off(&state));
    let whole = |state: &AppState, what: &str| {
        assert_eq!(state.shown_path(), Some(LARGE), "{what}");
        assert!(!shown_cut_off(state), "{what}");
    };

    // The diff computed again.
    state.toggle_whitespace();
    whole(&state, "whitespace");
    state.toggle_whitespace();
    state.expand_gap(1);
    whole(&state, "more context");
    state.toggle_full_context();
    whole(&state, "full context");
    state.toggle_full_context();
    whole(&state, "hunks again");

    // A setting previewed and taken back.
    state.open_settings();
    state.settings.draft.diff.context_lines += 2;
    state.apply_settings_live_preview(false);
    whole(&state, "a previewed setting");
    state.cancel_settings();
    whole(&state, "the setting taken back");

    // Its Source view is the same file, whole; and back.
    state.toggle_diff_source_mode();
    assert_eq!(state.main_view_mode, crate::MainViewMode::Source);
    whole(&state, "the source view");
    state.toggle_diff_source_mode();
    assert_eq!(state.main_view_mode, crate::MainViewMode::Diff);
    whole(&state, "the diff again");

    // Another file and back.
    state.select_file(PRICING);
    assert_eq!(state.shown_path(), Some(PRICING));
    state.select_file(LARGE);
    whole(&state, "selected again");

    // Another mode of the same review that has the file.
    state.set_target(DiffTarget::CommittedOnly);
    assert_eq!(state.config.target, DiffTarget::CommittedOnly);
    whole(&state, "another mode");
    state.set_target(DiffTarget::BranchAndWorkingTree);
    whole(&state, "the first mode again");

    // The file has grown since: it was asked for whole, and it is read whole.
    let size = state.focused.as_ref().unwrap().blobs.new_size;
    let mut grown = large_file_edited("changed on the branch");
    grown.push_str(&"one more line at the end\n".repeat(20_000));
    std::fs::write(fx.config.repo_path.join(LARGE), &grown).unwrap();
    state.reload_repo();
    whole(&state, "grown");
    let focused = state.focused.as_ref().unwrap();
    assert_eq!(focused.blobs.new_size, grown.len() as u64);
    assert!(focused.blobs.new_size > size);
}

#[test]
fn only_the_file_asked_for_is_loaded_over_the_limit_in_the_desktop_app() {
    let fx = create_large_file_fixture();
    let mut state = large_file_state(&fx);
    state.load_whole(LARGE, crate::MainViewMode::Diff);
    assert!(!shown_cut_off(&state));

    // Another changed file over the limit is cut off, whatever loads it.
    let cut_off = |state: &AppState, what: &str| {
        assert_eq!(state.shown_path(), Some(OTHER_LARGE), "{what}");
        assert!(shown_cut_off(state), "{what}");
    };
    state.select_file(OTHER_LARGE);
    cut_off(&state, "selected");
    state.reload_repo();
    cut_off(&state, "r");
    state.toggle_whitespace();
    cut_off(&state, "whitespace");
    let comment = store_file_comment(&state, OTHER_LARGE, "Generated?");
    state.resolve_comment(comment);
    cut_off(&state, "a comment resolved");
    state.toggle_diff_source_mode();
    cut_off(&state, "its source view");
    state.toggle_diff_source_mode();

    // Not for a setting that is previewed or taken back either.
    state.open_settings();
    state.settings.draft.diff.context_lines += 2;
    state.apply_settings_live_preview(false);
    cut_off(&state, "a previewed setting");
    state.cancel_settings();
    cut_off(&state, "the setting taken back");

    // And a file that is not in the change set, in Source view.
    state.open_repo_file(UNTOUCHED_LARGE, true);
    assert_eq!(state.shown_path(), Some(UNTOUCHED_LARGE));
    assert!(shown_cut_off(&state));

    // The one that was asked for still is whole.
    state.select_file(LARGE);
    assert!(!shown_cut_off(&state));
}

#[test]
fn load_anyway_is_forgotten_when_the_file_leaves_the_change_set_in_the_desktop_app() {
    let fx = create_large_file_fixture();
    let mut state = large_file_state(&fx);
    state.load_whole(LARGE, crate::MainViewMode::Diff);
    assert!(!shown_cut_off(&state));

    // A mode of this review the file is no change of: nothing of it is uncommitted.
    std::fs::write(
        fx.config.repo_path.join("tests/pricing_test.rs"),
        "// uncommitted\n",
    )
    .unwrap();
    state.set_target(DiffTarget::UncommittedOnly);
    let listed: Vec<&str> = state.entries.iter().map(|e| e.stat.path.as_str()).collect();
    assert_eq!(listed, ["tests/pricing_test.rs"]);

    // Back in the mode that has it: cut off until it is asked for again.
    state.set_target(DiffTarget::BranchAndWorkingTree);
    state.select_file(LARGE);
    assert_eq!(state.shown_path(), Some(LARGE));
    assert!(shown_cut_off(&state));
    state.load_whole(LARGE, crate::MainViewMode::Diff);
    assert!(!shown_cut_off(&state));
}

#[test]
fn load_anyway_is_forgotten_in_another_review() {
    let fx = create_large_file_fixture();
    // The pull request is the branch; `main` is checked out, with the same file edited
    // locally, so the file is a change of both reviews.
    let key = fetch_pull_request_locally(&fx);
    std::fs::write(
        fx.config.repo_path.join(LARGE),
        large_file_text("edited locally", |n| n == 3),
    )
    .unwrap();

    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = false;
    let branch_session = state.workspace.as_ref().unwrap().session.id;
    state.select_file(LARGE);
    assert!(shown_cut_off(&state));
    state.load_whole(LARGE, crate::MainViewMode::Diff);
    assert!(!shown_cut_off(&state));

    // The pull request's review has not been asked anything.
    state.set_target(key.target());
    assert_ne!(state.workspace.as_ref().unwrap().session.id, branch_session);
    state.select_file(LARGE);
    assert_eq!(state.shown_path(), Some(LARGE));
    assert!(shown_cut_off(&state));
    state.load_whole(LARGE, crate::MainViewMode::Diff);
    assert!(!shown_cut_off(&state));

    // And what was asked there does not come back with the branch.
    state.set_target(DiffTarget::BranchAndWorkingTree);
    assert_eq!(state.workspace.as_ref().unwrap().session.id, branch_session);
    state.select_file(LARGE);
    assert_eq!(state.shown_path(), Some(LARGE));
    assert!(shown_cut_off(&state));
}

#[test]
fn the_notice_does_not_come_back_while_a_reload_is_on_its_way() {
    let fx = create_large_file_fixture();
    let state = large_file_state(&fx).load_in_background();
    let mut rt = runtime(state, true);
    rt.update(|s, _| {
        s.load_whole(LARGE, crate::MainViewMode::Diff);
        s.settle();
    });
    rt.frame(1.0 / 60.0);
    assert!(!shown_cut_off(&rt.state));
    assert!(rt.find("btn-load-anyway").is_none());

    // Whatever is asked for, the pane shows the whole file in every frame until the last
    // answer is in, and after it.
    type Action = fn(&mut AppState);
    let actions: [(&str, Action); 4] = [
        ("a comment", |s| {
            s.open_composer(Some(100), Some(0));
            s.composer_body.text = "Why here?".to_string();
            s.submit_composer();
        }),
        ("a mark", |s| s.toggle_hunk_reviewed(0)),
        ("r", |s| s.reload_repo()),
        ("whitespace", |s| s.toggle_whitespace()),
    ];
    for (what, act) in actions {
        rt.update(|s, _| act(s));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.is_loading(), "{what}");
        let mut answers = 0;
        while rt.state.is_loading() {
            assert!(!shown_cut_off(&rt.state), "{what}, answer {answers}");
            assert!(rt.find("btn-load-anyway").is_none(), "{what}");
            rt.update(|s, _| assert!(s.apply_next_answer()));
            rt.frame(1.0 / 60.0);
            answers += 1;
        }
        assert!(answers >= 1, "{what}");
        assert_eq!(rt.state.shown_path(), Some(LARGE), "{what}");
        assert!(!shown_cut_off(&rt.state), "{what}");
        assert!(rt.find("btn-load-anyway").is_none(), "{what}");
    }
}

#[test]
fn load_anyway_in_source_view_holds_through_a_reload_on_the_readers_row() {
    let fx = create_large_file_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = false;
    // A file that is not in the change set.
    state.open_repo_file(UNTOUCHED_LARGE, true);
    assert_eq!(state.main_view_mode, crate::MainViewMode::Source);
    assert!(shown_cut_off(&state));
    state.focus = FocusPane::Diff;
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);

    click_then_frame(&mut rt, "btn-source-load-anyway");
    rest(&mut rt);
    assert!(!shown_cut_off(&rt.state));
    assert!(rt.find("btn-source-load-anyway").is_none());
    let lines = rt.state.source_lines().len();
    assert!(lines > 40_000);

    let first_line = rt.state.source_line_key(1);
    let (_, row_height) = span_of_key(&rt, &first_line).expect("line 1");
    scroll_main_to(&mut rt, 200_000.0);
    let offset = main_offset(&rt);
    assert!(offset > 150_000.0, "the source scrolled: {offset}");
    let near = (offset / row_height) as u32;
    let line = cursor_on_a_line_in_view(&mut rt, near..near + 200);
    assert_eq!(main_offset(&rt), offset);
    let cursor = (DiffSide::New, line);
    assert_eq!(cursor_line(&rt), Some(cursor));

    for what in ["r", "r again"] {
        rt.update(|s, _| s.reload_repo());
        rest(&mut rt);
        assert_eq!(rt.state.shown_path(), Some(UNTOUCHED_LARGE), "{what}");
        assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
        assert!(!shown_cut_off(&rt.state), "{what}");
        assert!(rt.find("btn-source-load-anyway").is_none(), "{what}");
        assert_eq!(rt.state.source_lines().len(), lines, "{what}");
        assert_eq!(main_offset(&rt), offset, "{what}");
        assert_eq!(cursor_line(&rt), Some(cursor), "{what}");
    }
}

#[test]
fn an_image_preview_says_that_the_file_has_comments() {
    use crate::preview::COMMENTS_NOTE_KEY;

    const IMAGE: &str = "assets/logo.png";
    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = false;
    state.select_file(IMAGE);
    assert!(state.preview.active, "images open as a preview");
    state.preview.wait_for_images();
    let mut rt = window_runtime(state);
    settle_frames(&mut rt);
    let note = |rt: &Runtime<AppState>| {
        rt.find(COMMENTS_NOTE_KEY)
            .map(|_| text_of_key(rt, COMMENTS_NOTE_KEY))
    };
    assert_eq!(note(&rt), None, "no comments, no note");

    // A comment written from the preview is about the file, and the preview stays up.
    window_key(&mut rt, Key::Text("c".into()), plain());
    rt.update(|s, _| {
        assert!(s.composer_open);
        assert_eq!(s.composer_line, None);
        s.composer_body.text = "Too large for an icon.".to_string();
        s.submit_composer();
    });
    settle_frames(&mut rt);
    assert!(rt.state.preview.active);
    assert_eq!(
        note(&rt).as_deref(),
        Some("1 comment on this file · M to read")
    );
    let first = rt.state.all_comments[0].id;
    assert_eq!(rt.state.all_comments[0].anchor_kind, AnchorKind::File);
    assert!(
        rt.find(&format!("inline-comment-{first}")).is_none(),
        "the preview shows the picture only"
    );

    // The note follows the comments: one marked addressed by an agent is still a comment,
    // a resolved one is counted as such, and a new one is added to the count.
    rt.update(|s, _| {
        let ws = s.workspace.as_ref().unwrap();
        ws.store.mark_comment_addressed(first).unwrap();
        s.reload_repo();
    });
    settle_frames(&mut rt);
    assert!(rt.state.preview.active);
    assert_eq!(
        note(&rt).as_deref(),
        Some("1 comment on this file · M to read")
    );
    rt.update(|s, _| s.resolve_comment(first));
    settle_frames(&mut rt);
    assert_eq!(
        note(&rt).as_deref(),
        Some("1 comment on this file, 1 resolved · M to read")
    );
    let second = store_file_comment(&rt.state, IMAGE, "And the old one was red.");
    rt.update(|s, _| s.reload_repo());
    settle_frames(&mut rt);
    assert_eq!(
        note(&rt).as_deref(),
        Some("2 comments on this file, 1 resolved · M to read")
    );

    // Pressing the note does what `M` does: the placeholder, with the comments under it.
    click_then_frame(&mut rt, COMMENTS_NOTE_KEY);
    settle_frames(&mut rt);
    assert!(!rt.state.preview.active);
    assert_eq!(note(&rt), None);
    let notice = rect_of_text_starting(&rt, "Binary file (");
    for id in [first, second] {
        let (top, _) = span_of_key(&rt, &format!("inline-comment-{id}")).expect("its card");
        assert!(top > notice[1]);
        assert_eq!(count_of_key(&rt, &format!("inline-comment-{id}")), 1);
    }
    window_key(&mut rt, Key::Text("M".into()), shift());
    assert!(rt.state.preview.active);
    assert!(note(&rt).is_some());

    // The Source view shows a file without its comments in either form, so it has no note.
    rt.update(|s, _| {
        s.open_repo_file(IMAGE, true);
        s.preview.wait_for_images();
    });
    settle_frames(&mut rt);
    assert!(rt.state.preview.active);
    assert_eq!(note(&rt), None);
}

// ---------------------------------------------------------------------------------------------
// Comparing the two pictures of a changed image
// ---------------------------------------------------------------------------------------------

/// A PNG of `width` × `height` in one colour, with the pixels in `dots` in another.
fn png_with_dots(width: u32, height: u32, rgba: [u8; 4], dots: &[(u32, u32, [u8; 4])]) -> Vec<u8> {
    let mut pixels: Vec<u8> = rgba
        .iter()
        .copied()
        .cycle()
        .take((width * height * 4) as usize)
        .collect();
    for (x, y, dot) in dots {
        let at = ((y * width + x) * 4) as usize;
        pixels[at..at + 4].copy_from_slice(dot);
    }
    glintdiff_core::preview::encode_png(width, height, &pixels).unwrap()
}

const SHOT: &str = "assets/shot.png";
const RESIZED: &str = "assets/resized.png";
const DRAWING: &str = "assets/drawing.svg";
const ADDED: &str = "assets/added.png";

/// A repository with a changed image of unchanged size in which one pixel differs, one
/// whose size changed, a changed SVG and an added image.
fn create_compare_fixture() -> Fixture {
    let fx = create_fixture();
    let repo = fx.config.repo_path.clone();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} failed");
    };
    let write = |path: &str, bytes: &[u8]| std::fs::write(repo.join(path), bytes).unwrap();
    let svg = |cx: u32| {
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"48\" height=\"24\"><circle cx=\"{cx}\" cy=\"12\" r=\"8\" fill=\"#08f\"/></svg>\n"
        )
    };

    git(&["checkout", "-q", "main"]);
    std::fs::create_dir_all(repo.join("assets")).unwrap();
    write(SHOT, &png_with_dots(40, 30, [20, 40, 60, 255], &[]));
    write(RESIZED, &png_with_dots(8, 6, [200, 0, 0, 255], &[]));
    write(DRAWING, svg(12).as_bytes());
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "images"]);

    git(&["checkout", "-q", "feat/safe-discount"]);
    git(&["merge", "-q", "main", "-m", "merge main"]);
    write(
        SHOT,
        &png_with_dots(40, 30, [20, 40, 60, 255], &[(7, 5, [20, 41, 60, 255])]),
    );
    write(RESIZED, &png_with_dots(12, 4, [200, 0, 0, 255], &[]));
    write(DRAWING, svg(20).as_bytes());
    write(ADDED, &png_with_dots(16, 16, [0, 255, 0, 255], &[]));
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "feat: new images"]);
    fx
}

/// A window on `path` of the comparison fixture, its pictures decoded and laid out.
fn compare_runtime(fx: &Fixture, path: &str) -> Runtime<AppState> {
    let mut state = AppState::from_config(fx.config.clone(), false);
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    state.inspector_open = false;
    state.select_file(path);
    assert!(state.preview.active, "images open as a preview");
    state.focus = FocusPane::Diff;
    state.preview.wait_for_images();
    let mut rt = window_runtime(state);
    settle_frames(&mut rt);
    rt
}

/// Lets a comparison that runs on its own thread finish, and draws what it found.
fn settle_comparison(rt: &mut Runtime<AppState>) {
    // A click is handled by the frame after it.
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.preview.wait_for_images());
    settle_frames(rt);
}

fn compare_mode(rt: &Runtime<AppState>) -> CompareMode {
    rt.state.preview.compare.mode
}

#[test]
fn a_changed_image_is_compared_in_four_modes_by_pointer_and_by_key() {
    use crate::compare_ui::{
        COMPARE_BAR_KEY, COMPARE_BOUNDS_KEY, COMPARE_CANVAS_KEY, COMPARE_DETAIL_KEY,
        COMPARE_DIVIDER_KEY, COMPARE_OPACITY_KEY,
    };

    let fx = create_compare_fixture();
    let mut rt = compare_runtime(&fx, SHOT);

    // It opens as it did before there were modes: old and new side by side, now named and
    // framed, with the mode switch under them.
    assert_eq!(compare_mode(&rt), CompareMode::TwoUp);
    assert!(rt.find(COMPARE_BAR_KEY).is_some());
    for key in ["preview-side-old", "preview-side-new"] {
        assert!(rt.find(key).is_some(), "missing {key}");
    }
    assert!(text_of_key(&rt, "preview-caption-old").starts_with("Old · PNG image · 40×30 · "));
    assert!(text_of_key(&rt, "preview-caption-new").starts_with("New · PNG image · 40×30 · "));
    assert!(rt.find(COMPARE_CANVAS_KEY).is_none());

    // By pointer: the second segment is Swipe, which puts both pictures on one stage.
    click(&mut rt, "compare-modes/segment1");
    settle_frames(&mut rt);
    assert_eq!(compare_mode(&rt), CompareMode::Swipe);
    for key in [
        COMPARE_CANVAS_KEY,
        COMPARE_DIVIDER_KEY,
        "compare-swipe-old",
        "compare-swipe-new",
        "compare-frame",
    ] {
        assert!(rt.find(key).is_some(), "missing {key}");
    }
    assert!(rt.find("preview-side-old").is_none());
    // Both pictures stay named above the stage.
    assert!(text_of_key(&rt, "preview-caption-old").starts_with("Old · "));
    assert!(text_of_key(&rt, "preview-caption-new").starts_with("New · "));

    // By key: `I` goes on to Onion Skin, which has the opacity slider.
    window_key(&mut rt, Key::Text("I".into()), shift());
    assert_eq!(compare_mode(&rt), CompareMode::OnionSkin);
    for key in [
        COMPARE_OPACITY_KEY,
        "compare-onion-old",
        "compare-onion-new",
    ] {
        assert!(rt.find(key).is_some(), "missing {key}");
    }
    assert!(rt.find(COMPARE_DIVIDER_KEY).is_none());
    assert!(!rt.state.preview.compare.holds_difference());

    // Then Difference, which is computed off the UI thread: one pixel of 1,200 differs, and
    // an outline says where.
    window_key(&mut rt, Key::Text("I".into()), shift());
    assert_eq!(compare_mode(&rt), CompareMode::Difference);
    assert!(rt.state.preview.compare.holds_difference());
    settle_comparison(&mut rt);
    assert_eq!(
        text_of_key(&rt, COMPARE_DETAIL_KEY),
        "1 of 1,200 pixels differ (<0.1%), within 1×1 px at 7,5"
    );
    let stats = *rt.state.preview.compare.difference_stats().expect("stats");
    assert_eq!((stats.differing, stats.compared), (1, 1200));
    assert!(rt.find(COMPARE_BOUNDS_KEY).is_some());
    assert!(rt.find(COMPARE_OPACITY_KEY).is_none());

    // And round to 2-up, which drops the difference image.
    window_key(&mut rt, Key::Text("I".into()), shift());
    assert_eq!(compare_mode(&rt), CompareMode::TwoUp);
    assert!(!rt.state.preview.compare.holds_difference());
    assert!(rt.find("preview-side-old").is_some());

    // The last segment is Difference again, and leaving it by pointer drops the image too.
    click(&mut rt, "compare-modes/segment3");
    settle_comparison(&mut rt);
    assert_eq!(compare_mode(&rt), CompareMode::Difference);
    assert!(rt.state.preview.compare.difference_stats().is_some());
    click(&mut rt, "compare-modes/segment2");
    settle_frames(&mut rt);
    assert_eq!(compare_mode(&rt), CompareMode::OnionSkin);
    assert!(!rt.state.preview.compare.holds_difference());
}

#[test]
fn the_mode_is_remembered_and_only_a_changed_image_has_it() {
    use crate::compare_ui::{COMPARE_BAR_KEY, COMPARE_CANVAS_KEY, COMPARE_DETAIL_KEY};

    let fx = create_compare_fixture();
    let mut rt = compare_runtime(&fx, SHOT);
    click(&mut rt, "compare-modes/segment1");
    settle_frames(&mut rt);
    rt.update(|s, _| s.preview.compare.set_swipe(0.25));

    // Another changed image opens in the mode the reader chose, with the divider where it
    // was left. Its two pictures have different sizes, so each has a frame of its own.
    rt.update(|s, _| {
        s.select_file(RESIZED);
        s.preview.wait_for_images();
    });
    settle_frames(&mut rt);
    assert_eq!(compare_mode(&rt), CompareMode::Swipe);
    assert_eq!(rt.state.preview.compare.swipe(), 0.25);
    assert!(rt.find(COMPARE_CANVAS_KEY).is_some());
    for key in ["compare-frame-old", "compare-frame-new"] {
        assert!(rt.find(key).is_some(), "missing {key}");
    }
    assert!(rt.find("compare-frame").is_none());
    assert!(
        text_of_key(&rt, "preview-image-facts").starts_with("Change: 8×6 → 12×4 · "),
        "the size change is said above the pictures"
    );

    // The pictures lie at their own sizes from the top left of an area as large as both:
    // the old one is narrower and taller than the new one.
    let rect = |rt: &Runtime<AppState>, key: &str| rt.presented(key).expect(key).0;
    let (canvas, old, new) = (
        rect(&rt, COMPARE_CANVAS_KEY),
        rect(&rt, "compare-frame-old"),
        rect(&rt, "compare-frame-new"),
    );
    let close = |a: f32, b: f32| (a - b).abs() < 0.75;
    assert!(
        close(old[0], canvas[0]) && close(old[1], canvas[1]),
        "{old:?}"
    );
    assert!(
        close(new[0], canvas[0]) && close(new[1], canvas[1]),
        "{new:?}"
    );
    assert!(close(new[2], canvas[2]), "the new picture is the wider one");
    assert!(
        close(old[3], canvas[3]),
        "the old picture is the taller one"
    );
    // Each keeps its own size: 8 of 12 columns wide, 4 of 6 rows tall.
    let ratio = |a: f32, b: f32, expected: f32| (a / b - expected).abs() < 0.02;
    assert!(ratio(old[2], new[2], 8.0 / 12.0), "{old:?} {new:?}");
    assert!(ratio(new[3], old[3], 4.0 / 6.0), "{old:?} {new:?}");
    assert!(ratio(canvas[2], canvas[3], 12.0 / 6.0), "{canvas:?}");

    // In Difference the area only one of them covers counts, and the line says so.
    click(&mut rt, "compare-modes/segment3");
    settle_comparison(&mut rt);
    assert_eq!(
        text_of_key(&rt, COMPARE_DETAIL_KEY),
        "32 of 64 pixels differ (50.0%), within 12×6 px at 0,0; the area only one image \
         covers counts as differing"
    );

    // A drawing has no pixels of its own to compare: the mode says so and decodes nothing.
    rt.update(|s, _| {
        s.diff_opts.expand_all_context = true;
        s.select_file(DRAWING);
        if !s.preview.active {
            s.toggle_preview();
        }
        s.preview.wait_for_images();
    });
    settle_comparison(&mut rt);
    assert!(rt.state.comparison_showing(), "an SVG pair is compared too");
    assert_eq!(
        text_of_key(&rt, COMPARE_DETAIL_KEY),
        "No difference image: only images made of pixels can be compared pixel by pixel."
    );
    assert!(rt.find(COMPARE_CANVAS_KEY).is_none());
    assert!(rt.state.preview.compare.difference_stats().is_none());
    // The other modes draw it.
    click(&mut rt, "compare-modes/segment2");
    settle_frames(&mut rt);
    assert!(rt.find(COMPARE_CANVAS_KEY).is_some());

    // An added image has one picture and nothing to compare it with: no bar, the picture
    // as before, and the keys do nothing.
    rt.update(|s, _| {
        s.select_file(ADDED);
        s.preview.wait_for_images();
    });
    settle_frames(&mut rt);
    assert!(!rt.state.comparison_showing());
    assert!(rt.find(COMPARE_BAR_KEY).is_none());
    assert!(rt.find(COMPARE_CANVAS_KEY).is_none());
    assert!(text_of_key(&rt, "preview-caption-new").starts_with("Added · PNG image · 16×16 · "));
    window_key(&mut rt, Key::Text("I".into()), shift());
    window_key(&mut rt, Key::Text("<".into()), plain());
    assert_eq!(compare_mode(&rt), CompareMode::OnionSkin);

    // So does the placeholder of a changed image, which shows no picture.
    rt.update(|s, _| {
        s.select_file(SHOT);
        s.preview.wait_for_images();
    });
    settle_frames(&mut rt);
    window_key(&mut rt, Key::Text("M".into()), shift());
    assert!(!rt.state.preview.active);
    assert!(rt.find(COMPARE_BAR_KEY).is_none());
    window_key(&mut rt, Key::Text("I".into()), shift());
    assert_eq!(compare_mode(&rt), CompareMode::OnionSkin);
}

#[test]
fn the_divider_and_the_opacity_move_by_key_and_by_pointer() {
    use crate::compare_ui::{COMPARE_CANVAS_KEY, COMPARE_DIVIDER_KEY, COMPARE_OPACITY_KEY};

    let fx = create_compare_fixture();
    let mut rt = compare_runtime(&fx, SHOT);
    let rect = |rt: &Runtime<AppState>, key: &str| rt.presented(key).expect(key).0;
    let swipe = |rt: &Runtime<AppState>| rt.state.preview.compare.swipe();
    let onion = |rt: &Runtime<AppState>| rt.state.preview.compare.onion();
    let close = |a: f32, b: f32| (a - b).abs() < 0.005;
    // Where the divider is drawn, as a fraction of the width of the pictures.
    let divider_at = |rt: &Runtime<AppState>| {
        let (canvas, divider) = (rect(rt, COMPARE_CANVAS_KEY), rect(rt, COMPARE_DIVIDER_KEY));
        (divider[0] + divider[2] / 2.0 - canvas[0]) / canvas[2]
    };

    // In 2-up the keys have nothing to move.
    window_key(&mut rt, Key::Text(">".into()), shift());
    assert_eq!((swipe(&rt), onion(&rt)), (0.5, 0.5));

    // Swipe: the divider starts in the middle, and `<` / `>` move it a step.
    click(&mut rt, "compare-modes/segment1");
    settle_frames(&mut rt);
    assert!(close(divider_at(&rt), 0.5), "{}", divider_at(&rt));
    window_key(&mut rt, Key::Text(">".into()), shift());
    assert!(close(swipe(&rt), 0.55), "{}", swipe(&rt));
    assert!(close(divider_at(&rt), 0.55), "{}", divider_at(&rt));
    for _ in 0..3 {
        window_key(&mut rt, Key::Text("<".into()), shift());
    }
    assert!(close(swipe(&rt), 0.40), "{}", swipe(&rt));
    assert!(close(divider_at(&rt), 0.40), "{}", divider_at(&rt));
    assert_eq!(onion(&rt), 0.5, "the opacity is another control");

    // It stops at the ends, where one picture shows alone.
    for _ in 0..30 {
        window_key(&mut rt, Key::Text("<".into()), shift());
    }
    assert_eq!(swipe(&rt), 0.0);
    assert!(rt.find("compare-swipe-old").is_none());
    assert!(rt.find("compare-swipe-new").is_some());
    for _ in 0..30 {
        window_key(&mut rt, Key::Text(">".into()), shift());
    }
    assert_eq!(swipe(&rt), 1.0);
    assert!(rt.find("compare-swipe-old").is_some());
    assert!(rt.find("compare-swipe-new").is_none());

    // By pointer: a drag of the divider moves it as far as the pointer went, and is not a
    // click on the picture, which would zoom it.
    rt.update(|s, _| s.preview.compare.set_swipe(0.5));
    settle_frames(&mut rt);
    let canvas = rect(&rt, COMPARE_CANVAS_KEY);
    let (x, y) = rt.find(COMPARE_DIVIDER_KEY).expect("the divider");
    let travel = canvas[2] * 0.2;
    rt.pointer_down(x, y);
    rt.pointer_move(x + travel / 2.0, y);
    rt.pointer_move(x + travel, y);
    rt.pointer_up(x + travel, y);
    settle_frames(&mut rt);
    assert!(close(swipe(&rt), 0.7), "{}", swipe(&rt));
    assert!(close(divider_at(&rt), 0.7), "{}", divider_at(&rt));
    assert!(!rt.state.preview.compare.zoom.zoomed());
    // A drag past the edge stops at it.
    let (x, y) = rt.find(COMPARE_DIVIDER_KEY).expect("the divider");
    rt.pointer_down(x, y);
    rt.pointer_move(x - canvas[2] * 2.0, y);
    rt.pointer_up(x - canvas[2] * 2.0, y);
    settle_frames(&mut rt);
    assert_eq!(swipe(&rt), 0.0);

    // Onion Skin: `<` / `>` lower and raise the opacity of the new picture.
    click(&mut rt, "compare-modes/segment2");
    settle_frames(&mut rt);
    window_key(&mut rt, Key::Text(">".into()), shift());
    window_key(&mut rt, Key::Text(">".into()), shift());
    assert!(close(onion(&rt), 0.6), "{}", onion(&rt));
    window_key(&mut rt, Key::Text("<".into()), shift());
    assert!(close(onion(&rt), 0.55), "{}", onion(&rt));
    assert_eq!(swipe(&rt), 0.0, "the divider is another control");
    for _ in 0..30 {
        window_key(&mut rt, Key::Text(">".into()), shift());
    }
    assert_eq!(onion(&rt), 1.0);

    // By pointer: a press on the slider's track puts the opacity there.
    let track = rect(&rt, COMPARE_OPACITY_KEY);
    let y = track[1] + track[3] / 2.0;
    rt.pointer_down(track[0] + track[2] * 0.25, y);
    rt.pointer_up(track[0] + track[2] * 0.25, y);
    settle_frames(&mut rt);
    assert!(
        (onion(&rt) - 0.25).abs() < 0.08,
        "a quarter of the way along: {}",
        onion(&rt)
    );
    let before = onion(&rt);
    rt.pointer_down(track[0] + track[2] * 0.25, y);
    rt.pointer_move(track[0] + track[2] * 0.75, y);
    rt.pointer_up(track[0] + track[2] * 0.75, y);
    settle_frames(&mut rt);
    assert!(onion(&rt) > before + 0.3, "{} after {before}", onion(&rt));
}

#[test]
fn the_stacked_modes_share_one_zoom_and_the_stage_keeps_its_place() {
    use crate::compare_ui::COMPARE_BAR_KEY;
    use crate::preview::{COMMENTS_NOTE_KEY, ZoomStep};

    let fx = create_compare_fixture();
    let mut rt = compare_runtime(&fx, SHOT);
    store_file_comment(&rt.state, SHOT, "Is the dot meant to be there?");
    rt.update(|s, _| {
        s.reload_repo();
        s.preview.wait_for_images();
    });
    settle_frames(&mut rt);
    let rect = |rt: &Runtime<AppState>, key: &str| rt.presented(key).expect(key).0;

    // Where things are in 2-up.
    let note = rect(&rt, COMMENTS_NOTE_KEY);
    let bar = rect(&rt, COMPARE_BAR_KEY);
    let stage_top = rect(&rt, "preview-stage-old")[1];
    assert_eq!(
        text_of_key(&rt, COMMENTS_NOTE_KEY),
        "1 comment on this file · M to read"
    );

    // Every other mode: the note about the comments is where it was, so is the bar, and the
    // stage starts and ends where the stages of 2-up do.
    let mut stages = Vec::new();
    for segment in [1, 2, 3] {
        click(&mut rt, &format!("compare-modes/segment{segment}"));
        settle_comparison(&mut rt);
        let mode = compare_mode(&rt);
        assert_eq!(rect(&rt, COMMENTS_NOTE_KEY), note, "{mode:?}");
        assert_eq!(rect(&rt, COMPARE_BAR_KEY), bar, "{mode:?}");
        let stage = rect(&rt, "compare-stage");
        assert_eq!(stage[1], stage_top, "{mode:?}");
        stages.push(stage);
    }
    assert!(stages.iter().all(|stage| *stage == stages[0]), "{stages:?}");

    // The three share one zoom: zoomed in one, it is zoomed in the next, and 2-up keeps its
    // own. The file is small, so its actual size is the fit and `+` goes above it.
    let zoomed = |rt: &Runtime<AppState>| rt.state.preview.compare.zoom.zoomed();
    assert!(!zoomed(&rt));
    window_key(&mut rt, Key::Text("+".into()), shift());
    assert!(zoomed(&rt));
    assert!(!rt.state.preview.new_zoom.zoomed());
    assert!(!rt.state.preview.old_zoom.zoomed());
    for segment in [1, 2, 3, 2] {
        click(&mut rt, &format!("compare-modes/segment{segment}"));
        settle_comparison(&mut rt);
        assert!(zoomed(&rt), "{:?}", compare_mode(&rt));
    }
    // Fit and the button of the bar act on it too.
    window_key(&mut rt, Key::Text("0".into()), plain());
    assert!(!zoomed(&rt));
    click(&mut rt, "btn-zoom-in");
    settle_frames(&mut rt);
    assert!(zoomed(&rt));
    rt.update(|s, tx| s.zoom_preview(ZoomStep::Fit, tx));
    assert!(!zoomed(&rt));

    // In 2-up the keys zoom the two stages, not the shared one.
    click(&mut rt, "compare-modes/segment0");
    settle_frames(&mut rt);
    window_key(&mut rt, Key::Text("+".into()), shift());
    assert!(rt.state.preview.new_zoom.zoomed());
    assert!(!zoomed(&rt));

    // Another file starts fitted, in whatever mode.
    click(&mut rt, "compare-modes/segment1");
    window_key(&mut rt, Key::Text("+".into()), shift());
    assert!(zoomed(&rt));
    rt.update(|s, _| {
        s.select_file(RESIZED);
        s.preview.wait_for_images();
    });
    settle_frames(&mut rt);
    assert!(!zoomed(&rt));
}

#[test]
fn the_comparison_keys_are_text_in_a_field_and_the_difference_follows_the_file() {
    let fx = create_compare_fixture();
    let mut rt = compare_runtime(&fx, SHOT);
    click(&mut rt, "compare-modes/segment1");
    settle_frames(&mut rt);
    let untouched = |rt: &Runtime<AppState>| {
        assert_eq!(compare_mode(rt), CompareMode::Swipe);
        assert_eq!(rt.state.preview.compare.swipe(), 0.5);
    };

    // In the command palette, the comment composer and the filter of the symbol list the
    // keys are what they type.
    press(&mut rt, Key::Command('k'), command());
    assert!(rt.state.palette_open);
    for key in ["I", "<", ">"] {
        text_key(&mut rt, key);
    }
    assert_eq!(rt.state.palette_query.text, "I<>");
    untouched(&rt);
    press(&mut rt, Key::Escape, plain());
    assert!(!rt.state.palette_open);

    press(&mut rt, Key::Text("c".into()), plain());
    assert!(rt.state.composer_open);
    for key in ["I", "<", ">"] {
        text_key(&mut rt, key);
    }
    assert_eq!(rt.state.composer_body.text, "I<>");
    untouched(&rt);
    press(&mut rt, Key::Escape, plain());
    assert!(!rt.state.composer_open);

    rt.update(|s, _| {
        s.inspector_open = true;
        s.inspector_tab = crate::InspectorTab::AstSymbols;
    });
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| tx.focus(crate::symbols_ui::SYMBOL_FILTER_INPUT_KEY, false));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.symbol_filter.focused);
    for key in ["I", "<", ">"] {
        text_key(&mut rt, key);
    }
    assert_eq!(rt.state.symbol_filter.text, "I<>");
    untouched(&rt);
    rt.update(|s, tx| {
        s.set_symbol_filter("");
        s.inspector_open = false;
        tx.blur();
    });
    rt.frame(1.0 / 60.0);

    // With the keyboard back in the pane they are the comparison's again.
    press(&mut rt, Key::Text(">".into()), shift());
    assert!(rt.state.preview.compare.swipe() > 0.5);

    // The difference image belongs to the file in the pane: another file has its own, a
    // reload keeps it, and the placeholder holds none.
    click(&mut rt, "compare-modes/segment3");
    settle_comparison(&mut rt);
    let differing = |rt: &Runtime<AppState>| {
        rt.state
            .preview
            .compare
            .difference_stats()
            .map(|stats| stats.differing)
    };
    assert_eq!(differing(&rt), Some(1));
    rt.update(|s, _| s.select_file(RESIZED));
    settle_comparison(&mut rt);
    assert_eq!(differing(&rt), Some(32));
    rt.update(|s, _| s.reload_repo());
    settle_comparison(&mut rt);
    assert_eq!(compare_mode(&rt), CompareMode::Difference);
    assert_eq!(differing(&rt), Some(32));
    press(&mut rt, Key::Text("M".into()), shift());
    assert!(!rt.state.preview.active);
    assert!(!rt.state.preview.compare.holds_difference());
    press(&mut rt, Key::Text("M".into()), shift());
    settle_comparison(&mut rt);
    assert_eq!(differing(&rt), Some(32));

    // An answer that arrives after the reader left Difference is not kept.
    rt.update(|s, _| {
        s.select_file(SHOT);
        assert!(s.preview.compare.holds_difference(), "on its way");
        s.set_compare_mode(CompareMode::OnionSkin);
        s.preview.wait_for_images();
        assert!(!s.preview.compare.holds_difference());
    });
}

#[test]
fn a_reload_keeps_the_difference_picture_and_the_zoom() {
    use crate::compare_ui::COMPARE_CANVAS_KEY;

    let fx = create_compare_fixture();
    let mut rt = compare_runtime(&fx, RESIZED);
    click(&mut rt, "compare-modes/segment3");
    settle_comparison(&mut rt);
    window_key(&mut rt, Key::Text("+".into()), shift());
    let differing = |rt: &Runtime<AppState>| {
        rt.state
            .preview
            .compare
            .difference_stats()
            .map(|stats| stats.differing)
    };
    let zoomed = |rt: &Runtime<AppState>| rt.state.preview.compare.zoom.zoomed();
    assert_eq!(differing(&rt), Some(32));
    assert!(zoomed(&rt));

    // A reload of the same file (after a comment, with `r`) leaves the picture and the zoom
    // where they are. The new side is the file on disk, which may have changed, so it is
    // compared again behind the picture.
    rt.update(|s, _| s.reload_repo());
    assert!(rt.state.preview.compare.is_comparing());
    assert_eq!(differing(&rt), Some(32), "shown until it is compared again");
    assert!(zoomed(&rt));
    rt.frame(1.0 / 60.0);
    assert!(rt.find(COMPARE_CANVAS_KEY).is_some());
    assert!(rt.find("compare-note").is_none());
    settle_comparison(&mut rt);
    assert!(!rt.state.preview.compare.is_comparing());
    assert_eq!(differing(&rt), Some(32));
    assert!(zoomed(&rt));

    // When the file did change, the picture of the version before stays until the new one
    // is there, and then the count is the new one.
    std::fs::write(
        fx.config.repo_path.join(RESIZED),
        png_with_dots(12, 4, [200, 0, 0, 255], &[(0, 0, [0, 0, 200, 255])]),
    )
    .unwrap();
    rt.update(|s, _| s.reload_repo());
    assert_eq!(differing(&rt), Some(32));
    settle_comparison(&mut rt);
    assert_eq!(differing(&rt), Some(33));
    assert!(zoomed(&rt));

    // Another file starts over.
    rt.update(|s, _| s.select_file(SHOT));
    assert_eq!(differing(&rt), None);
    assert!(!zoomed(&rt));
    settle_comparison(&mut rt);
    assert_eq!(differing(&rt), Some(1));
}

#[test]
fn a_comparison_nobody_waits_for_is_not_made() {
    use crate::compare_ui::{Request, compare_off_thread};
    use std::sync::Arc;

    let cache = rune::ImageCache::new(Arc::new(|| {}));
    let request = |old: Vec<u8>| {
        Arc::new(Request {
            old_path: "shot.png".to_string(),
            old,
            new_path: "shot.png".to_string(),
            new: png_with_dots(4, 4, [9, 9, 9, 255], &[(1, 1, [0, 0, 0, 255])]),
        })
    };

    // The state of the pane owns the two images: while it waits, they are compared.
    let wanted = request(png_with_dots(4, 4, [9, 9, 9, 255], &[]));
    let (_, stats) = compare_off_thread(&cache, &Arc::downgrade(&wanted)).unwrap();
    assert_eq!((stats.differing, stats.compared), (1, 16));

    // Once it has gone on to another file the images are gone with it, and the thread whose
    // turn comes then has nothing to decode. Bytes that are no image show that it did not try.
    let gone = request(b"not an image".to_vec());
    let waiting = Arc::downgrade(&gone);
    drop(gone);
    assert_eq!(
        compare_off_thread(&cache, &waiting).unwrap_err(),
        "the comparison is no longer needed"
    );
}

#[test]
fn every_comparison_mode_has_a_scene() {
    use crate::compare_ui::{COMPARE_BAR_KEY, COMPARE_CANVAS_KEY};

    let fx = create_compare_fixture();
    let scene = |name: &str| {
        SCENES
            .iter()
            .find(|(scene, _)| *scene == name)
            .unwrap_or_else(|| panic!("no scene {name}"))
            .1
    };
    for dark in [true, false] {
        let mut rt = runtime(AppState::from_config(fx.config.clone(), false), dark);
        for (name, mode, canvas) in [
            ("compare-2up", CompareMode::TwoUp, false),
            ("compare-swipe", CompareMode::Swipe, true),
            ("compare-onion", CompareMode::OnionSkin, true),
            ("compare-difference", CompareMode::Difference, true),
            ("compare-sizes", CompareMode::OnionSkin, true),
        ] {
            rt.update(|s, _| scene(name)(s));
            settle_frames(&mut rt);
            assert_eq!(compare_mode(&rt), mode, "{name}");
            assert!(rt.state.comparison_showing(), "{name}");
            assert!(rt.find(COMPARE_BAR_KEY).is_some(), "{name} dark={dark}");
            assert_eq!(rt.find(COMPARE_CANVAS_KEY).is_some(), canvas, "{name}");
        }
        // The scenes that were there before show a picture as it opens, whatever mode the
        // scene before them left.
        for name in ["preview-image", "preview-comments"] {
            rt.update(|s, _| scene(name)(s));
            settle_frames(&mut rt);
            assert_eq!(compare_mode(&rt), CompareMode::TwoUp, "{name}");
            assert!(rt.find(COMPARE_CANVAS_KEY).is_none(), "{name}");
        }
        // The scene of two sizes picks the image whose size changed.
        rt.update(|s, _| scene("compare-sizes")(s));
        settle_frames(&mut rt);
        assert_eq!(rt.state.shown_path(), Some(RESIZED));
        assert!(rt.find("compare-frame-old").is_some());
    }
}

#[test]
fn the_scenes_show_a_binary_file_with_comments_and_change_no_other_file() {
    use crate::preview::COMMENTS_NOTE_KEY;

    let scene = |name: &str| {
        SCENES
            .iter()
            .find(|(scene, _)| *scene == name)
            .map(|(_, setup)| *setup)
            .unwrap_or_else(|| panic!("no scene {name}"))
    };
    let fx = create_preview_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = runtime(state, true);

    // Nothing is stored: the comments of the scenes are canned.
    rt.update(|s, _| scene("binary-comments")(s));
    settle_frames(&mut rt);
    assert!(!rt.state.preview.active);
    let screen = drawn_text(&rt);
    assert!(screen.contains("Binary file ("), "{screen}");
    assert!(
        screen.contains("Is this the final artwork, or a placeholder?"),
        "{screen}"
    );
    // The reply's author, and under it the reply's body.
    assert!(
        screen.contains("↳ assistant (agent)\n· 2h ago\nAdded in the next commit."),
        "{screen}"
    );
    assert!(rt.state.all_comments.is_empty());

    rt.update(|s, _| scene("preview-comments")(s));
    settle_frames(&mut rt);
    assert!(rt.state.preview.active);
    assert_eq!(
        text_of_key(&rt, COMMENTS_NOTE_KEY),
        "2 comments on this file · M to read"
    );
    assert!(rt.state.all_comments.is_empty());

    // A stored comment is shown in place of the canned ones.
    let path = rt.state.selected_path.clone().unwrap();
    store_file_comment(&rt.state, &path, "A stored comment.");
    rt.update(|s, _| {
        s.refresh_entries();
        scene("binary-comments")(s);
    });
    settle_frames(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some(path.as_str()));
    let screen = drawn_text(&rt);
    assert!(screen.contains("A stored comment."), "{screen}");
    assert!(!screen.contains("final artwork"), "{screen}");
}

#[test]
fn a_comment_on_a_hunk_shows_under_the_header_of_its_hunk_in_both_layouts() {
    use glintdiff_core::store::CommentState;

    let fx = create_rows_fixture(0);
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file(LONG);
    // Five hunks: edits at lines 100, 450 and 800, whitespace changes at 250 and 600.
    let hashes: Vec<String> = {
        let hunks = &state.focused.as_ref().unwrap().diff.hunks;
        hunks.iter().map(|h| h.hunk_hash.clone()).collect()
    };
    assert_eq!(hashes.len(), 5);
    let first_line = state.focused.as_ref().unwrap().diff.hunks[0].new_start;

    // Comments on a hunk as a whole: no line, the hash of the hunk. No gesture of either app
    // stores one ("Note" on a hunk's header stores a comment on the hunk's first line), so
    // they are written to the store here.
    let ws = state.workspace.as_ref().unwrap();
    let mut ids = Vec::new();
    for (anchor_kind, line, hunk_hash, body) in [
        (
            AnchorKind::Hunk,
            None,
            Some(hashes[0].as_str()),
            "on hunk 1",
        ),
        (
            AnchorKind::Hunk,
            None,
            Some(hashes[1].as_str()),
            "on the whitespace hunk",
        ),
        (
            AnchorKind::Hunk,
            None,
            Some("the hash of no hunk of this file"),
            "on a hunk that is gone",
        ),
        (AnchorKind::Line, Some(100), None, "on new 100"),
        (
            AnchorKind::Hunk,
            None,
            Some(hashes[0].as_str()),
            "also on hunk 1",
        ),
    ] {
        ids.push(
            ws.store
                .add_comment(&NewComment {
                    session_id: ws.session.id,
                    path: Some(LONG.into()),
                    anchor_kind,
                    side: DiffSide::New,
                    start_line: line,
                    end_line: line,
                    hunk_hash: hunk_hash.map(str::to_string),
                    label: "question".into(),
                    blocking: false,
                    body: body.into(),
                    snippet: None,
                })
                .unwrap()
                .id,
        );
    }
    state.refresh_entries();
    state.select_file(LONG);
    let mut rt = runtime(state, true);
    settle_frames(&mut rt);

    let card = |index: usize| format!("inline-comment-{}", ids[index]);
    // The comments that have a row in the pane, top to bottom.
    let in_pane = |rt: &Runtime<AppState>| -> Vec<i64> {
        let focused = rt.state.focused.as_ref().unwrap();
        let rows = rt.state.diff_rows();
        rows.rows()
            .iter()
            .filter_map(|&row| crate::rows::comment_of_row(row, focused))
            .map(|c| c.id)
            .collect()
    };
    // Whether the element keyed `below` starts where the one keyed `above` ends.
    let directly_under = |rt: &Runtime<AppState>, below: &str, above: &str| -> bool {
        let (Some((top, _)), Some((above_top, above_height))) =
            (span_of_key(rt, below), span_of_key(rt, above))
        else {
            panic!("{below} and {above} are both built");
        };
        (top - (above_top + above_height)).abs() < 0.5
    };
    let state_of = |rt: &Runtime<AppState>, index: usize| {
        let focused = rt.state.focused.as_ref().unwrap();
        let found = focused.comments.iter().find(|c| c.id == ids[index]);
        found.map(|c| c.state)
    };

    for layout in [DiffLayoutMode::SideBySide, DiffLayoutMode::Unified] {
        rt.update(|s, _| s.diff_layout = layout);
        scroll_main_to(&mut rt, 0.0);
        // Each comment on a hunk under that hunk's header, in the order they were written;
        // the one whose hunk the file does not have is not in the pane.
        assert_eq!(in_pane(&rt), [ids[0], ids[4], ids[3], ids[1]], "{layout:?}");
        assert!(directly_under(&rt, &card(0), "hunk-hdr-0"), "{layout:?}");
        assert!(directly_under(&rt, &card(4), &card(0)), "{layout:?}");
        // Then the lines of the hunk, with the comment on line 100 under its line.
        let line = rt.state.diff_line_key(DiffSide::New, first_line);
        assert!(directly_under(&rt, &line, &card(4)), "{layout:?}");
        let line = rt.state.diff_line_key(DiffSide::New, 100);
        assert!(directly_under(&rt, &card(3), &line), "{layout:?}");
        assert!(rt.find(&card(2)).is_none(), "{layout:?}");

        // The comment on the second hunk is under that one's header, further down.
        let key = rt.state.main_row_key(&format!("diff-comment-{}", ids[1]));
        rt.update(|_, tx| tx.scroll_into_view(key));
        settle_frames(&mut rt);
        assert!(directly_under(&rt, &card(1), "hunk-hdr-1"), "{layout:?}");
    }

    // Its controls are the ones a comment under a line has, and act on that comment.
    scroll_main_to(&mut rt, 0.0);
    click_then_frame(&mut rt, &format!("resolve-btn-{}", ids[4]));
    assert_eq!(state_of(&rt, 4), Some(CommentState::Resolved));
    assert_eq!(state_of(&rt, 0), Some(CommentState::Open));
    settle_frames(&mut rt);
    assert!(directly_under(&rt, &card(4), &card(0)));
    click_then_frame(&mut rt, &format!("reopen-btn-{}", ids[4]));
    assert_eq!(state_of(&rt, 4), Some(CommentState::Open));

    // Without whitespace changes the second hunk is no hunk: its comment has none to be
    // under. The first hunk has other neighbours and the same lines, and keeps its comments.
    rt.update(|s, _| s.toggle_whitespace());
    settle_frames(&mut rt);
    assert_eq!(rt.state.focused.as_ref().unwrap().diff.hunks.len(), 3);
    assert_eq!(in_pane(&rt), [ids[0], ids[4], ids[3]]);
    scroll_main_to(&mut rt, 0.0);
    assert!(directly_under(&rt, &card(0), "hunk-hdr-0"));
    assert!(rt.find(&card(1)).is_none());

    // The Comments tab lists every comment of the review, in the pane or not.
    let listed: Vec<i64> = rt.state.all_comments.iter().map(|c| c.id).collect();
    for id in &ids {
        assert!(listed.contains(id), "{id} in {listed:?}");
    }
    rt.update(|s, _| {
        s.inspector_open = true;
        s.inspector_tab = crate::InspectorTab::Comments;
    });
    settle_frames(&mut rt);
    let in_tab = rt
        .elements()
        .into_iter()
        .filter(|e| e.path.contains("inspector-drawer") && e.path.contains(&card(2)))
        .count();
    assert!(in_tab > 0, "the comment whose hunk is gone is in the tab");
}

#[test]
fn keys_on_a_file_without_lines_scroll_its_comments_and_never_act_on_a_line() {
    use crate::preview::DIFF_SCROLL_KEY;

    const BINARY: &str = "assets/broken.png";
    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = false;
    state.focus = FocusPane::Diff;
    // More comments than the pane holds.
    let ids: Vec<i64> = (1..=20)
        .map(|n| store_file_comment(&state, BINARY, &format!("comment {n}")))
        .collect();
    state.refresh_entries();
    // The cursor is on a line of another file first.
    state.select_file("src/pricing.rs");
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    text_key(&mut rt, "j");
    assert!(cursor_line(&rt).is_some(), "a line of the text file");
    rt.update(|s, _| s.select_file(BINARY));
    rest(&mut rt);
    assert_eq!(cursor_line(&rt), None, "the binary file has no line");
    let card = |index: usize| format!("inline-comment-{}", ids[index]);
    assert!(row_is_visible(&rt, DIFF_SCROLL_KEY, &card(0)));
    assert!(!row_is_visible(&rt, DIFF_SCROLL_KEY, &card(19)));

    // The keys that move the cursor in a file with lines scroll this one.
    assert_eq!(main_offset(&rt), 0.0);
    text_key(&mut rt, "j");
    let after_j = main_offset(&rt);
    assert!(after_j > 0.0);
    text_key(&mut rt, "k");
    assert!(main_offset(&rt) < after_j);
    press(&mut rt, Key::Text("G".into()), shift());
    assert!(row_is_visible(&rt, DIFF_SCROLL_KEY, &card(19)));
    assert!(!row_is_visible(&rt, DIFF_SCROLL_KEY, &card(0)));
    text_key(&mut rt, "g");
    text_key(&mut rt, "g");
    assert_eq!(main_offset(&rt), 0.0);
    assert_eq!(cursor_line(&rt), None);

    // There is no hunk to mark, and the key says so.
    text_key(&mut rt, "x");
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("The cursor is on no hunk.")
    );
    // `c` comments on the file, not on the line the cursor was on in the other file.
    text_key(&mut rt, "c");
    assert!(rt.state.composer_open);
    assert!(field_has_focus(&rt, crate::COMPOSER_INPUT_KEY));
    assert_eq!(rt.state.composer_line, None);
    press(&mut rt, Key::Text("from the keyboard".into()), plain());
    press(&mut rt, Key::Enter, plain());
    assert!(!rt.state.composer_open);
    let stored = rt
        .state
        .all_comments
        .iter()
        .find(|c| c.body == "from the keyboard")
        .expect("the comment is stored");
    assert_eq!(stored.anchor_kind, AnchorKind::File);
    assert_eq!(stored.path.as_deref(), Some(BINARY));
    assert_eq!(stored.start_line, None);
}

#[test]
fn an_action_on_a_row_lands_on_the_same_line_after_the_diff_is_computed_again() {
    let fx = create_rows_fixture(0);
    let mut rt = rows_runtime(&fx, LONG);
    rt.update(|s, _| s.diff_layout = DiffLayoutMode::Unified);
    settle_frames(&mut rt);
    let hunk_of_line = |rt: &Runtime<AppState>, line: u32| -> usize {
        let focused = rt.state.focused.as_ref().unwrap();
        focused
            .diff
            .hunks
            .iter()
            .position(|h| h.lines.iter().any(|l| l.new_line == Some(line)))
            .unwrap_or_else(|| panic!("no hunk shows line {line}"))
    };
    let press_line = |rt: &mut Runtime<AppState>, line: u32| {
        let key = rt.state.diff_line_key(DiffSide::New, line);
        rt.update(|_, tx| tx.scroll_into_view(key));
        settle_frames(rt);
        rt.state.active_diff_cursor = None;
        // The line's own element, inside its row.
        click_then_frame(rt, &format!("diff-line-u-new-{line}"));
        cursor_line(rt)
    };

    // Five hunks: three edits and two changes of whitespace only. Line 450 is in the third.
    assert_eq!(rt.state.focused.as_ref().unwrap().diff.hunks.len(), 5);
    assert_eq!(hunk_of_line(&rt, 450), 2);
    assert_eq!(press_line(&mut rt, 450), Some((DiffSide::New, 450)));

    // Without whitespace changes the hunks are numbered anew: line 450 is in the second.
    rt.update(|s, _| s.toggle_whitespace());
    settle_frames(&mut rt);
    assert_eq!(rt.state.focused.as_ref().unwrap().diff.hunks.len(), 3);
    assert_eq!(hunk_of_line(&rt, 450), 1);
    assert_eq!(press_line(&mut rt, 450), Some((DiffSide::New, 450)));
    // "Mark Hunk" on the header above it marks that hunk.
    click_then_frame(&mut rt, "hunk-toggle-1");
    settle_frames(&mut rt);
    let statuses = rt.state.focused.as_ref().unwrap().hunk_statuses.clone();
    assert_eq!(statuses[1], glintdiff_core::store::DerivedStatus::Reviewed);
    assert_eq!(
        statuses[0],
        glintdiff_core::store::DerivedStatus::Unreviewed
    );
    assert_eq!(
        statuses[2],
        glintdiff_core::store::DerivedStatus::Unreviewed
    );

    // More context above the hunk moves every row below it; the line is still the line.
    click_then_frame(&mut rt, "expand-gap-1");
    settle_frames(&mut rt);
    assert_eq!(rt.state.diff_opts.expanded_gaps.get(&1), Some(&20));
    assert!(
        rt.state
            .diff_rows()
            .row_of_line(DiffSide::New, 430)
            .is_some()
    );
    assert_eq!(press_line(&mut rt, 450), Some((DiffSide::New, 450)));
    assert_eq!(press_line(&mut rt, 431), Some((DiffSide::New, 431)));

    // A reload of the repository, and the whitespace changes back.
    rt.update(|s, _| s.reload_repo());
    settle_frames(&mut rt);
    assert_eq!(press_line(&mut rt, 450), Some((DiffSide::New, 450)));
    rt.update(|s, _| s.toggle_whitespace());
    settle_frames(&mut rt);
    assert_eq!(rt.state.focused.as_ref().unwrap().diff.hunks.len(), 5);
    assert_eq!(press_line(&mut rt, 800), Some((DiffSide::New, 800)));
    assert_eq!(press_line(&mut rt, 450), Some((DiffSide::New, 450)));

    // The same in the Split layout, on the old side.
    rt.update(|s, _| s.diff_layout = DiffLayoutMode::SideBySide);
    settle_frames(&mut rt);
    let key = rt.state.diff_line_key(DiffSide::Old, 450);
    rt.update(|_, tx| tx.scroll_into_view(key));
    settle_frames(&mut rt);
    click_then_frame(&mut rt, "diff-line-s-old-450");
    assert_eq!(cursor_line(&rt), Some((DiffSide::Old, 450)));
}

#[test]
fn a_row_built_for_the_file_before_an_answer_does_not_act_on_the_file_after_it() {
    let fx = create_rows_fixture(0);
    let mut state = AppState::from_config(fx.config.clone(), false).load_in_background();
    state.select_file(LONG);
    state.settle();
    let mut rt = runtime(state, true);
    settle_frames(&mut rt);
    assert_eq!(rt.state.focused.as_ref().unwrap().diff.hunks.len(), 5);
    // The third hunk (line 450) and the gap row above it, in the middle of the pane.
    let third = rt.state.diff_line_key(DiffSide::New, 450);
    rt.update(|_, tx| tx.scroll_center_in_instant(crate::preview::DIFF_SCROLL_KEY, third));
    settle_frames(&mut rt);
    let in_pane = ["hunk-toggle-2", "expand-gap-2", "diff-line-s-new-450"];
    for key in in_pane {
        assert!(
            row_is_visible(&rt, crate::preview::DIFF_SCROLL_KEY, key),
            "{key} is in the pane"
        );
    }
    let reviewed = |rt: &Runtime<AppState>| -> Vec<bool> {
        let focused = rt.state.focused.as_ref().unwrap();
        focused
            .hunk_statuses
            .iter()
            .map(|s| *s == glintdiff_core::store::DerivedStatus::Reviewed)
            .collect()
    };

    // A frame takes the worker's answers first, then runs the input that came in since the
    // frame before, and only then builds the rows again. So a click can reach a row built for
    // the diff with five hunks when the diff without whitespace changes, which has three, is
    // already the one in the pane. Hunk 2 of the five is the edit of line 450; hunk 2 of the
    // three is the edit of line 800.
    for key in in_pane {
        rt.update(|s, _| {
            s.toggle_whitespace();
            s.settle();
        });
        let hunks = rt.state.focused.as_ref().unwrap().diff.hunks.len();
        assert_eq!(hunks, 3);
        rt.state.active_diff_cursor = None;
        rt.state.status_message = None;
        click_then_frame(&mut rt, key);
        rt.update(|s, _| s.settle());
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some("The file in the pane changed. Try again."),
            "{key}"
        );
        assert_eq!(
            reviewed(&rt),
            vec![false; hunks],
            "{key}: nothing was marked"
        );
        assert_eq!(cursor_line(&rt), None, "{key}: no line was made the cursor");
        assert!(rt.state.diff_opts.expanded_gaps.is_empty(), "{key}");

        // Back to the diff with five hunks, and a frame that builds its rows.
        rt.update(|s, _| {
            s.toggle_whitespace();
            s.settle();
        });
        settle_frames(&mut rt);
    }

    // The same click on rows that are the pane's acts on them.
    assert_eq!(rt.state.focused.as_ref().unwrap().diff.hunks.len(), 5);
    rt.state.status_message = None;
    click_then_frame(&mut rt, "hunk-toggle-2");
    rt.update(|s, _| s.settle());
    settle_frames(&mut rt);
    assert_eq!(reviewed(&rt), [false, false, true, false, false]);
    assert_eq!(rt.state.status_message, None);
}

#[test]
fn navigator_rows_show_their_file_as_it_is_now_and_move_only_when_asked() {
    let fx = create_rows_fixture(12);
    let mut rt = rows_runtime(&fx, LONG);
    rt.update(|s, _| s.nav_mode = crate::NavViewMode::FlatChurn);
    // Rows slide to their places when the order changes.
    for _ in 0..120 {
        rt.frame(1.0 / 60.0);
    }
    let order = |rt: &Runtime<AppState>| rt.state.ordered_visible_paths();
    let before = order(&rt);
    let last = before.last().cloned().unwrap();
    assert_ne!(before[0], last);
    let top_of = |rt: &Runtime<AppState>, path: &str| {
        span_of_key(rt, &format!("file-row-{path}")).map(|s| s.0)
    };
    let last_top = top_of(&rt, &last).expect("the last row is built");

    // Its line counts arrive later than the row: the row shows them and stays where it is.
    rt.update(|s, _| {
        let entry = s.entries.iter_mut().find(|e| e.stat.path == last).unwrap();
        entry.stat.additions = 98_765;
    });
    settle_frames(&mut rt);
    assert!(drawn_text(&rt).contains("+98765"));
    assert_eq!(order(&rt), before);
    assert_eq!(top_of(&rt, &last), Some(last_top));

    // Asked to, the list is sorted again: the file with the most changed lines is first.
    rt.update(|s, _| s.nav_rows_changed());
    for _ in 0..120 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(order(&rt)[0], last);
    assert!(top_of(&rt, &last).unwrap() < last_top);
}

#[test]
fn expanding_context_shows_the_lines_it_reveals_where_the_gap_row_was() {
    use crate::preview::DIFF_SCROLL_KEY;

    let fx = create_rows_fixture(0);
    let mut rt = rows_runtime(&fx, LONG);
    let offset = |rt: &Runtime<AppState>| rt.state.preview.text_scroll_offset();
    let first_line = |rt: &Runtime<AppState>, hunk: usize| {
        rt.state.focused.as_ref().unwrap().diff.hunks[hunk].new_start
    };

    // The pane is at its top, and the first row is the gap above the first hunk, which
    // starts three lines before the edit of line 100.
    assert_eq!(offset(&rt), 0.0);
    assert_eq!(
        rt.state.diff_rows().get(0),
        Some(crate::rows::DiffRow::Gap { gap: 0 })
    );
    assert_eq!(first_line(&rt, 0), 97);
    let gap_at = span_of_key(&rt, "expand-gap-0").expect("the gap row is built");
    click_then_frame(&mut rt, "expand-gap-0");
    settle_frames(&mut rt);
    // Twenty more lines above the hunk: they are in the pane, under the gap row, which is
    // where it was. The pane did not move down with the lines it showed before.
    assert_eq!(first_line(&rt, 0), 77);
    assert_eq!(offset(&rt), 0.0);
    assert_eq!(span_of_key(&rt, "expand-gap-0"), Some(gap_at));
    for line in [77, 96] {
        let key = rt.state.diff_line_key(DiffSide::New, line);
        assert!(row_is_visible(&rt, DIFF_SCROLL_KEY, &key), "line {line}");
    }

    // The same for a gap in the middle of a long diff, scrolled to the top edge of the pane:
    // the gap above the hunk of line 1000 in the file with many hunks.
    rt.update(|s, _| s.select_file(HUNKS));
    settle_frames(&mut rt);
    let hunk = rt
        .state
        .focused
        .as_ref()
        .unwrap()
        .diff
        .hunks
        .iter()
        .position(|h| h.new_start == 997)
        .expect("the hunk of line 1000");
    let gap = format!("expand-gap-{hunk}");
    let key = rt.state.diff_line_key(DiffSide::New, 1000);
    rt.update(|_, tx| tx.scroll_center_in_instant(crate::preview::DIFF_SCROLL_KEY, key));
    settle_frames(&mut rt);
    // Scrolled so that the pane's top edge cuts through the gap row: nothing above it shows.
    let (pane, _) = rt.presented(DIFF_SCROLL_KEY).unwrap();
    for _ in 0..3 {
        let (gap_top, _) = span_of_key(&rt, &gap).expect("the gap above line 1000");
        let to = offset(&rt) + gap_top - pane[1] + 4.0;
        scroll_main_to(&mut rt, to);
    }
    let to = offset(&rt);
    let gap_at = span_of_key(&rt, &gap).unwrap();
    assert!(
        gap_at.0 < pane[1] && gap_at.0 + gap_at.1 > pane[1] + 10.0,
        "the gap row is the first row in the pane: {gap_at:?} in {pane:?}"
    );
    click_then_frame(&mut rt, &gap);
    settle_frames(&mut rt);
    assert_eq!(first_line(&rt, hunk), 977);
    assert_eq!(span_of_key(&rt, &gap), Some(gap_at));
    assert_eq!(offset(&rt), to);
    for line in [977, 996] {
        let key = rt.state.diff_line_key(DiffSide::New, line);
        assert!(row_is_visible(&rt, DIFF_SCROLL_KEY, &key), "line {line}");
    }
}

#[test]
fn the_row_being_read_stays_where_it_is_when_rows_above_it_go_or_come() {
    let fx = create_rows_fixture(0);
    let mut rt = rows_runtime(&fx, HUNKS);
    let offset = |rt: &Runtime<AppState>| rt.state.preview.text_scroll_offset();
    let hunks = |rt: &Runtime<AppState>| rt.state.focused.as_ref().unwrap().diff.hunks.len();

    for layout in [DiffLayoutMode::SideBySide, DiffLayoutMode::Unified] {
        rt.update(|s, _| s.diff_layout = layout);
        settle_frames(&mut rt);
        assert_eq!(hunks(&rt), 50);
        // Reading the edit of line 1000, in the middle of the pane. Far above it are four
        // hunks whose change is whitespace only.
        let key = rt.state.diff_line_key(DiffSide::New, 1000);
        rt.update(|_, tx| {
            tx.scroll_center_in_instant(crate::preview::DIFF_SCROLL_KEY, key.clone())
        });
        settle_frames(&mut rt);
        let (reading, before) = (span_of_key(&rt, &key).unwrap(), offset(&rt));

        // Without whitespace changes those hunks are gone, and with them their rows above
        // the reader: the pane is scrolled less far, and line 1000 has not moved on screen.
        rt.update(|s, _| s.toggle_whitespace());
        settle_frames(&mut rt);
        assert_eq!(hunks(&rt), 46);
        assert_eq!(span_of_key(&rt, &key), Some(reading), "{layout:?}");
        assert!(
            offset(&rt) < before - 100.0,
            "{layout:?}: {} from {before}",
            offset(&rt)
        );

        // And back: the rows come in above the reader.
        rt.update(|s, _| s.toggle_whitespace());
        settle_frames(&mut rt);
        assert_eq!(hunks(&rt), 50);
        assert_eq!(span_of_key(&rt, &key), Some(reading), "{layout:?}");
        assert!(
            offset(&rt) > before - 100.0,
            "{layout:?}: {} from {before}",
            offset(&rt)
        );

        // A reload of the repository keeps it too.
        rt.update(|s, _| s.reload_repo());
        settle_frames(&mut rt);
        assert_eq!(span_of_key(&rt, &key), Some(reading), "{layout:?}");
    }
}

/// What each text element that ends in the note of a cut line shows after the line's start:
/// the note, with how many characters of the line are drawn before it.
fn cut_line_notes(rt: &Runtime<AppState>) -> Vec<(usize, String)> {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.text)
        .filter_map(|text| {
            let at = text.rfind(" … ")?;
            text.ends_with("on this line")
                .then(|| (text[..at].chars().count(), text[at + 1..].to_string()))
                .or_else(|| {
                    text.ends_with("including changes")
                        .then(|| (text[..at].chars().count(), text[at + 1..].to_string()))
                })
        })
        .collect()
}

#[test]
fn a_very_long_line_is_drawn_to_a_limit_and_says_when_the_rest_is_changed() {
    let limit = glintdiff_core::MAX_LINE_DISPLAY_CHARS;
    let hidden = BUNDLE_LINE_CHARS - limit;
    assert_eq!(hidden, 20_000);
    let plain = "… 20,000 more characters on this line".to_string();
    let changed = "… 20,000 more characters on this line, including changes".to_string();

    let fx = create_rows_fixture(0);
    let mut rt = rows_runtime(&fx, BUNDLE);
    let focused = rt.state.focused.as_ref().unwrap();
    assert_eq!((focused.diff.additions, focused.diff.deletions), (2, 2));

    // Unified: the unchanged first line ends in the plain note. Both versions of the third
    // line differ only in their last word, which is not drawn: their note says that changes
    // are among what is left out. Each line is drawn up to the limit, cut between two
    // characters (the third line is made of two-byte ones).
    rt.update(|s, _| s.diff_layout = DiffLayoutMode::Unified);
    settle_frames(&mut rt);
    let mut notes = cut_line_notes(&rt);
    notes.sort();
    assert_eq!(
        notes,
        [
            (limit, plain.clone()),
            (limit, changed.clone()),
            (limit, changed.clone())
        ]
    );

    // Split: the same three texts, the unchanged line once on each side.
    rt.update(|s, _| s.diff_layout = DiffLayoutMode::SideBySide);
    settle_frames(&mut rt);
    let mut notes = cut_line_notes(&rt);
    notes.sort();
    assert_eq!(
        notes,
        [
            (limit, plain.clone()),
            (limit, plain.clone()),
            (limit, changed.clone()),
            (limit, changed.clone())
        ]
    );
    // Nothing of a line is drawn beyond the limit and its note.
    let longest = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.text)
        .map(|text| text.chars().count())
        .max()
        .unwrap();
    assert_eq!(longest, limit + 1 + changed.chars().count());

    // The Source view shows the file as it is: no line of it is a change.
    rt.update(|s, _| s.open_repo_file(BUNDLE, true));
    settle_frames(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(
        cut_line_notes(&rt),
        [(limit, plain.clone()), (limit, plain.clone())]
    );
    // The short line between them is drawn as ever.
    assert!(drawn_text(&rt).contains("let version = 2;"));
}

fn sample_pull_request() -> glintdiff_core::providers::PullRequestInfo {
    glintdiff_core::providers::PullRequestInfo {
        provider: "github".into(),
        number: 55,
        url: "https://github.com/acme/repo/pull/55".into(),
        title: "Safe discount calculation".into(),
        body: String::new(),
        base_ref: "main".into(),
        head_ref: "feat/safe-discount".into(),
        state: "open".into(),
        checks: Vec::new(),
        threads: Vec::new(),
        fetched_at: chrono::Utc::now(),
        ..Default::default()
    }
}

/// The review state of `path` as the change list has it.
fn status_of(state: &AppState, path: &str) -> glintdiff_core::store::DerivedStatus {
    state
        .entries
        .iter()
        .find(|e| e.stat.path == path)
        .expect("a changed file")
        .status
}

#[test]
fn actions_on_the_shown_file_do_nothing_while_another_file_is_loading() {
    use glintdiff_core::store::DerivedStatus;

    let fx = create_fixture();
    let mut state = background_state(&fx);
    let still_loading = format!("Still loading {PRICING_TEST}.");
    let refused = |state: &mut AppState, what: &str| {
        assert_eq!(
            state.status_message.as_deref(),
            Some(still_loading.as_str()),
            "{what} says why nothing happened"
        );
        assert_eq!(state.outstanding_requests(), 1, "{what} asked for nothing");
        state.status_message = None;
    };

    // The next file is selected and on its way; the pane still shows the first one.
    state.select_file(PRICING_TEST);
    assert_eq!(focused_path(&state), Some(PRICING));

    // Mark reviewed: the file in the pane is not the selected one.
    state.toggle_focused_file_reviewed();
    refused(&mut state, "marking the file reviewed");
    state.toggle_hunk_reviewed(0);
    refused(&mut state, "marking a hunk reviewed");

    // Comment: its line and hunk would be of the file in the pane.
    state.open_composer(Some(2), Some(0));
    assert!(!state.composer_open);
    refused(&mut state, "opening the composer");

    // Expand: the gap is one of the diff in the pane.
    state.expand_gap(0);
    assert!(state.diff_opts.expanded_gaps.is_empty());
    refused(&mut state, "expanding context");

    // Go to definition and peek: the cursor is in the file in the pane.
    state.trigger_code_nav_at_cursor(false, None);
    refused(&mut state, "go to definition");
    state.trigger_code_nav_at_cursor(true, None);
    refused(&mut state, "peek");

    // Open in the editor: the line is one of the file in the pane.
    state.open_in_editor(2);
    refused(&mut state, "opening the editor");

    // Nothing was stored against either file, and nothing popped up.
    state.settle();
    assert_eq!(focused_path(&state), Some(PRICING_TEST));
    assert_eq!(status_of(&state, PRICING), DerivedStatus::Unreviewed);
    assert_eq!(status_of(&state, PRICING_TEST), DerivedStatus::Unreviewed);
    assert!(state.all_comments.is_empty());
    assert!(state.peek_snippet.is_none() && state.def_picker.is_none());
    let ws = state.workspace.as_ref().unwrap();
    assert!(
        ws.store
            .list_file_reviews(ws.session.id)
            .unwrap()
            .is_empty(),
        "no review state was written"
    );

    // Once the selected file is in the pane the same actions work, on that file.
    state.toggle_focused_file_reviewed();
    state.settle();
    assert_eq!(status_of(&state, PRICING_TEST), DerivedStatus::Reviewed);
    assert_eq!(status_of(&state, PRICING), DerivedStatus::Unreviewed);
    state.open_composer(Some(1), Some(0));
    assert!(state.composer_open);
}

#[test]
fn a_second_action_waits_for_the_first_one_to_come_back() {
    use glintdiff_core::store::DerivedStatus;

    let fx = create_fixture();
    let mut state = background_state(&fx);

    // Marking the file reviewed stores it and asks for the list and the file again. A second
    // press before those are back would toggle from a status that is no longer the stored one.
    state.toggle_focused_file_reviewed();
    assert_eq!(state.outstanding_requests(), 2);
    state.toggle_focused_file_reviewed();
    assert_eq!(
        state.outstanding_requests(),
        2,
        "the second press asked for nothing"
    );
    assert_eq!(
        state.status_message.as_deref(),
        Some(format!("Still loading {PRICING}.").as_str())
    );
    state.settle();
    assert_eq!(status_of(&state, PRICING), DerivedStatus::Reviewed);

    // Back in the pane, the next press toggles it off again.
    state.toggle_focused_file_reviewed();
    state.settle();
    assert_eq!(status_of(&state, PRICING), DerivedStatus::Unreviewed);
}

#[test]
fn a_comment_draft_survives_answers_that_arrive_while_it_is_typed() {
    let fx = create_fixture();
    let mut state = background_state(&fx);

    state.open_composer(Some(2), Some(0));
    assert!(state.composer_open);
    state.composer_body = rune::TextEdit::new("Why saturating here?");
    let anchor = (
        state.composer_line,
        state.composer_hunk_hash.clone(),
        state.composer_snippet.clone(),
    );
    let draft_is_kept = |state: &AppState| {
        assert!(state.composer_open);
        assert_eq!(state.composer_body.text, "Why saturating here?");
        assert_eq!(
            (
                state.composer_line,
                state.composer_hunk_hash.clone(),
                state.composer_snippet.clone()
            ),
            anchor
        );
    };

    // The change list comes back (the assistant finished a turn), the file list arrives,
    // the pull request is synced, and the whole review is reloaded with its file.
    state.refresh_entries();
    state.ensure_repo_files_loaded();
    state.sync_external();
    state.settle();
    draft_is_kept(&state);
    state.reload_repo();
    assert!(state.is_loading());
    draft_is_kept(&state);
    state.settle();
    draft_is_kept(&state);
    assert_eq!(
        state.status_message.as_deref(),
        Some("Reloaded repository.")
    );

    // The draft is stored against the file it was written on.
    state.submit_composer();
    state.settle();
    assert!(!state.composer_open);
    assert_eq!(state.all_comments.len(), 1);
    assert_eq!(state.all_comments[0].path.as_deref(), Some(PRICING));
    assert_eq!(state.all_comments[0].body, "Why saturating here?");
    assert_eq!(state.all_comments[0].start_line, Some(2));
}

#[test]
fn a_jump_into_a_file_that_is_not_loaded_finishes_when_it_arrives() {
    let fx = create_fixture();
    let mut state = background_state(&fx);

    state.navigate_to_target(PRICING_TEST.to_string(), 2, DiffSide::New, true, None);
    // Nothing moved yet: the file is on its way.
    assert_eq!(state.selected_path.as_deref(), Some(PRICING_TEST));
    assert_eq!(focused_path(&state), Some(PRICING));
    assert!(state.highlighted_line.is_none());
    assert!(state.pending_scroll_key.is_none());

    state.settle();
    assert_eq!(focused_path(&state), Some(PRICING_TEST));
    assert_eq!(
        state.highlighted_line,
        Some((PRICING_TEST.to_string(), 2, DiffSide::New))
    );
    assert_eq!(state.active_diff_cursor, Some((DiffSide::New, 2, None)));
    assert_eq!(
        state.pending_scroll_key,
        Some(state.diff_line_key(DiffSide::New, 2))
    );
    assert_eq!(
        state.status_message.as_deref(),
        Some(format!("Jumped to {PRICING_TEST}:2").as_str())
    );

    // A jump the reviewer walks away from is forgotten: selecting another file before the
    // jump's file arrives ends on that file, with no line highlighted in it.
    state.highlighted_line = None;
    state.pending_scroll_key = None;
    state.navigate_to_target(PRICING.to_string(), 3, DiffSide::New, true, None);
    state.select_file(PRICING_TEST);
    state.settle();
    assert_eq!(focused_path(&state), Some(PRICING_TEST));
    assert!(state.highlighted_line.is_none());
    assert!(state.pending_scroll_key.is_none());

    // A file that is not in the diff is read as source, and the jump lands there. With only
    // uncommitted changes under review, nothing is changed and every file is such a file.
    let mut config = fx.config.clone();
    config.target = DiffTarget::UncommittedOnly;
    let mut state = AppState::from_config(config, false).load_in_background();
    assert!(state.entries.is_empty());
    state.navigate_to_target(PRICING.to_string(), 2, DiffSide::New, true, None);
    assert!(state.source_view.is_none());
    assert!(state.highlighted_line.is_none());
    state.settle();
    assert_eq!(state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(state.shown_path(), Some(PRICING));
    assert_eq!(
        state.highlighted_line,
        Some((PRICING.to_string(), 2, DiffSide::New))
    );
    assert_eq!(state.pending_scroll_key, Some(state.source_line_key(2)));
}

#[test]
fn a_definition_looked_up_for_a_file_the_reviewer_left_is_dropped() {
    let fx = create_fixture();
    let mut state = background_state(&fx);

    // Peek at the first changed line, then move on before the answer.
    state.trigger_code_nav_at_cursor(true, None);
    assert_eq!(state.outstanding_requests(), 1);
    state.select_file(PRICING_TEST);
    state.settle();
    assert_eq!(focused_path(&state), Some(PRICING_TEST));
    assert!(state.peek_snippet.is_none());
    assert!(state.def_picker.is_none());
    assert_ne!(
        state
            .status_message
            .as_deref()
            .map(|m| m.contains("definition")),
        Some(true),
        "the answer for the file left behind says nothing either"
    );
}

#[test]
fn a_reload_drops_what_was_asked_before_it_and_asks_again_after() {
    let fx = create_fixture();
    let mut state = background_state(&fx);

    // A file is on its way when the review is reloaded, and another is picked meanwhile.
    state.select_file(PRICING_TEST);
    state.reload_repo();
    assert_eq!(state.outstanding_requests(), 2);
    state.open_repo_file(PRICING, true);
    assert_eq!(
        state.outstanding_requests(),
        2,
        "nothing is asked of a review that is being resolved"
    );
    // Neither does a definition lookup go out.
    state.trigger_code_nav_at_cursor(true, None);
    assert_eq!(state.outstanding_requests(), 2);

    // The diff asked for before the reload arrives first and is dropped.
    assert!(state.apply_next_answer());
    assert_eq!(focused_path(&state), Some(PRICING));
    assert_eq!(state.main_view_mode, crate::MainViewMode::Diff);

    // The reload arrives: what was picked last is asked for now.
    assert!(state.apply_next_answer());
    assert_eq!(
        state.status_message.as_deref(),
        Some("Reloaded repository.")
    );
    assert_eq!(
        state.outstanding_requests(),
        2,
        "the file picked last, and the stats of the new list"
    );
    state.settle();
    assert_eq!(state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(state.shown_path(), Some(PRICING));
    assert!(state.shows_selected_file());

    // A target that does not resolve leaves the review as it was, and the file picked while
    // it was being resolved still arrives.
    let missing = glintdiff_core::pull_request::PullRequestKey::new("origin", 99).unwrap();
    state.set_target(missing.target());
    state.select_file(PRICING_TEST);
    assert_eq!(state.outstanding_requests(), 1);
    state.settle();
    assert_eq!(state.config.target, DiffTarget::BranchAndWorkingTree);
    assert_eq!(
        state.workspace.as_ref().unwrap().target,
        DiffTarget::BranchAndWorkingTree
    );
    assert_eq!(focused_path(&state), Some(PRICING_TEST));
    assert_eq!(state.main_view_mode, crate::MainViewMode::Diff);
    assert!(
        state
            .status_message
            .as_deref()
            .unwrap()
            .starts_with("Reload failed:"),
        "{:?}",
        state.status_message
    );
}

#[test]
fn show_all_files_lists_in_the_background() {
    let fx = create_fixture();
    let mut rt = runtime(background_state(&fx), true);

    rt.update(|s, _| s.set_nav_scope(crate::NavScope::AllFiles));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.is_listing_repo_files());
    assert!(rt.state.repo_files.is_empty());
    // Asking again while the list is on its way does not ask twice.
    rt.update(|s, _| s.open_palette());
    assert_eq!(rt.state.outstanding_requests(), 1);

    rt.update(|s, _| s.settle());
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.is_listing_repo_files());
    assert_eq!(rt.state.repo_files, vec![PRICING, PRICING_TEST]);
}

#[test]
fn a_review_is_published_once_and_the_sync_runs_once() {
    let fx = create_fixture();
    let mut state = background_state(&fx);

    // The pull request is synced on the worker; a second press while it runs adds nothing.
    state.sync_external();
    assert!(state.is_syncing_external());
    state.sync_external();
    assert_eq!(state.outstanding_requests(), 1);
    state.settle();
    assert!(!state.is_syncing_external());
    assert!(
        state
            .status_message
            .as_deref()
            .unwrap()
            .starts_with("Synced no PR"),
        "{:?}",
        state.status_message
    );

    // Publishing needs the explicit confirmation of the dialog, as before.
    state.external.pull_request = Some(sample_pull_request());
    state.open_publish_modal();
    assert!(state.publish_open);
    state.publish_summary = rune::TextEdit::new("Looks good.");
    state.submit_publish_review();
    assert!(state.is_publishing());
    assert!(!state.publish_open);
    assert_eq!(state.outstanding_requests(), 1);

    // While that review is on its way the dialog does not open and nothing is sent again.
    state.open_publish_modal();
    assert!(!state.publish_open);
    assert_eq!(
        state.status_message.as_deref(),
        Some("A review is already being published.")
    );
    state.publish_open = true;
    state.submit_publish_review();
    assert_eq!(state.outstanding_requests(), 1, "one review, sent once");
    assert!(!state.publish_open);

    // The outcome is reported as before. The fixture has no remote, so nothing leaves the
    // machine: the provider refuses before any request.
    state.settle();
    assert!(!state.is_publishing());
    assert_eq!(
        state.status_message.as_deref(),
        Some(
            "Publish failed: config error: repository has no Git remote configured for PR \
             publishing"
        )
    );
    // After the answer the dialog opens again.
    state.open_publish_modal();
    assert!(state.publish_open);
}

#[test]
fn a_file_the_review_does_not_change_takes_no_new_comment() {
    // Only uncommitted changes are under review: one file is changed, the other is not.
    let fx = create_fixture();
    std::fs::write(
        fx.config.repo_path.join(PRICING_TEST),
        "#[test]\nfn clamps_pct() {\n    assert_eq!(50, 50);\n}\n",
    )
    .unwrap();
    let mut config = fx.config.clone();
    config.target = DiffTarget::UncommittedOnly;
    let mut rt = window_runtime(AppState::from_config(config, false));
    let refusal = format!(
        "{PRICING} is not changed in this review. Comments can only be added to changed files."
    );

    // The unchanged file is read in its Source view; `c` opens nothing and says why, and the
    // cursor stays where it was.
    rt.update(|s, _| {
        s.open_repo_file(PRICING, true);
        s.focus = FocusPane::Diff;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.shown_path(), Some(PRICING));
    let cursor = rt.state.active_diff_cursor;
    window_key(&mut rt, Key::Text("c".into()), plain());
    assert!(!rt.state.composer_open);
    assert_eq!(rt.state.status_message.as_deref(), Some(refusal.as_str()));
    assert_eq!(rt.state.active_diff_cursor, cursor);
    // The palette's "Comment" goes the same way.
    rt.update(|s, _| {
        s.status_message = None;
        s.execute_palette_action(crate::PaletteAction::OpenCommentComposer);
    });
    assert!(!rt.state.composer_open);
    assert_eq!(rt.state.status_message.as_deref(), Some(refusal.as_str()));
    // A draft on that file (written while it was changed, say) is not accepted either.
    rt.update(|s, _| {
        let ws = s.workspace.as_ref().unwrap();
        let draft = glintdiff_core::store::NewComment {
            session_id: ws.session.id,
            path: Some(PRICING.into()),
            anchor_kind: AnchorKind::File,
            side: DiffSide::New,
            start_line: None,
            end_line: None,
            hunk_hash: None,
            label: "comment".into(),
            blocking: false,
            body: "Pin this.".into(),
            snippet: None,
        };
        let proposal = ws.store.add_comment_proposal(&draft, "assistant").unwrap();
        s.assistant.proposals = ws
            .store
            .list_comment_proposals(ws.session.id, true)
            .unwrap();
        s.status_message = None;
        s.accept_proposal(proposal.id);
    });
    assert_eq!(rt.state.status_message.as_deref(), Some(refusal.as_str()));
    let ws = rt.state.workspace.as_ref().unwrap();
    assert!(
        ws.store
            .list_comments(ws.session.id, None)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        ws.store
            .list_comment_proposals(ws.session.id, true)
            .unwrap()
            .len(),
        1,
        "the draft stays for the reviewer to dismiss"
    );

    // The changed file takes one in its Source view and in its diff.
    rt.update(|s, _| s.open_repo_file(PRICING_TEST, true));
    rt.frame(1.0 / 60.0);
    window_key(&mut rt, Key::Text("c".into()), plain());
    assert!(rt.state.composer_open);
    rt.update(|s, _| {
        s.composer_open = false;
        s.toggle_diff_source_mode();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Diff);
    rt.update(|s, _| s.open_composer(None, None));
    assert!(rt.state.composer_open);

    // A review with no changes: every file is refused.
    let clean = create_fixture();
    let mut config = clean.config.clone();
    config.target = DiffTarget::UncommittedOnly;
    let mut state = AppState::from_config(config, false);
    assert!(state.entries.is_empty());
    state.open_repo_file(PRICING, true);
    state.open_composer(None, None);
    assert!(!state.composer_open);
    assert_eq!(
        state.status_message.as_deref(),
        Some(
            format!(
                "{PRICING} is not changed in this review. Comments can only be added to \
                 changed files."
            )
            .as_str()
        )
    );
}

#[test]
fn v_in_the_source_view_of_an_unchanged_file_marks_no_other_file() {
    use glintdiff_core::store::DerivedStatus;

    // Only uncommitted changes are under review: one file is changed, the other is not.
    let fx = create_fixture();
    std::fs::write(
        fx.config.repo_path.join(PRICING_TEST),
        "#[test]\nfn clamps_pct() {\n    assert_eq!(50, 50);\n}\n",
    )
    .unwrap();
    let mut config = fx.config.clone();
    config.target = DiffTarget::UncommittedOnly;
    let mut state = AppState::from_config(config, false);
    assert_eq!(focused_path(&state), Some(PRICING_TEST));

    // The unchanged file opens as source. The diff loaded before it is still in memory,
    // but it is not what the pane shows.
    state.open_repo_file(PRICING, true);
    assert_eq!(state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(state.shown_path(), Some(PRICING));
    assert_eq!(focused_path(&state), Some(PRICING_TEST));

    // `v` and a hunk toggle used to mark that other file. Now they say why nothing happens.
    for toggle in [
        AppState::toggle_focused_file_reviewed as fn(&mut AppState),
        |s: &mut AppState| s.toggle_hunk_reviewed(0),
    ] {
        state.status_message = None;
        toggle(&mut state);
        assert_eq!(
            state.status_message.as_deref(),
            Some("This file has no diff in this review.")
        );
        assert_eq!(status_of(&state, PRICING_TEST), DerivedStatus::Unreviewed);
    }
    let ws = state.workspace.as_ref().unwrap();
    assert!(
        ws.store
            .list_file_reviews(ws.session.id)
            .unwrap()
            .is_empty()
    );

    // In the source view of the changed file itself, `v` marks that file as before.
    state.open_repo_file(PRICING_TEST, true);
    assert_eq!(state.main_view_mode, crate::MainViewMode::Source);
    state.toggle_focused_file_reviewed();
    assert_eq!(status_of(&state, PRICING_TEST), DerivedStatus::Reviewed);
}

#[test]
fn the_worker_wakes_the_window_and_the_poll_hook_applies_the_answer() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fx = create_fixture();
    let mut state = background_state(&fx);
    let woken = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&woken);
    state.set_worker_waker(std::sync::Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));

    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);

    // `j` moves the navigator's cursor: over the heading of the next group, then to the
    // next file, which it selects. The key handler only asks for the file; the frame that
    // runs the handler gives the worker a few milliseconds and goes on without the answer
    // if needed.
    for _ in 0..2 {
        rt.key(KeyEvent {
            key: Key::Text("j".into()),
            mods: plain(),
        });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING_TEST));

    // The worker asks for a frame once it has answered; that frame's poll applies the answer.
    let waited = std::time::Instant::now();
    while woken.load(Ordering::SeqCst) == 0 {
        assert!(
            waited.elapsed() < std::time::Duration::from_secs(30),
            "the worker never woke the window"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(focused_path(&rt.state), Some(PRICING_TEST));
    assert!(!rt.state.is_loading());
    assert!(rt.find(crate::views::LOADING_LABEL_KEY).is_none());
}

#[test]
fn the_loading_scene_shows_the_previous_file_and_names_the_next() {
    let fx = create_fixture();
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    let (_, loading) = SCENES
        .iter()
        .find(|(name, _)| *name == "loading")
        .expect("the loading scene");
    rt.update(|s, _| loading(s));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING_TEST));
    assert_eq!(focused_path(&rt.state), Some(PRICING));
    assert!(rt.find(crate::views::LOADING_LABEL_KEY).is_some());
    assert!(rt.find("diff-file-header").is_some());
}

/// The fixture with pull request #7 fetched and `main` checked out: the branch review is one
/// locally edited file, the pull request's review is the two files of the feature commit.
fn background_state_with_a_fetched_pull_request(
    fx: &Fixture,
) -> (AppState, glintdiff_core::pull_request::PullRequestKey) {
    let key = fetch_pull_request_locally(fx);
    let state = AppState::from_config(fx.config.clone(), false).load_in_background();
    assert_eq!(state.shown_path(), Some(PRICING));
    assert_eq!(state.entries.len(), 1);
    (state, key)
}

#[test]
fn a_failed_switch_that_overtook_another_leaves_worker_and_window_on_one_review() {
    use glintdiff_core::store::{CommentState, DerivedStatus};

    let fx = create_fixture();
    let (mut state, key) = background_state_with_a_fetched_pull_request(&fx);
    let branch_session = state.workspace.as_ref().unwrap().session.id;
    // A comment of the branch review, to change while the switches are on their way.
    state.open_composer(Some(1), None);
    state.composer_body = rune::TextEdit::new("Remove before merging.");
    state.submit_composer();
    state.settle();
    let comment = state.all_comments[0].id;

    // A switch to the pull request is sent, and before it is answered another one to a pull
    // request that is not fetched. The worker resolves the first, then fails on the second.
    let missing = glintdiff_core::pull_request::PullRequestKey::new("origin", 99).unwrap();
    state.set_target(key.target());
    state.set_target(missing.target());
    // Meanwhile a comment is resolved: stored at once, listed when the worker is back.
    state.resolve_comment(comment);
    state.settle();

    // The window is on the branch, as before, and says why.
    assert_eq!(state.config.target, DiffTarget::BranchAndWorkingTree);
    assert!(
        state
            .status_message
            .as_deref()
            .unwrap()
            .starts_with("Reload failed:"),
        "{:?}",
        state.status_message
    );
    let ws = state.workspace.as_ref().unwrap();
    assert_eq!(ws.target, DiffTarget::BranchAndWorkingTree);
    assert_eq!(ws.context.branch_name, "main");
    assert_eq!(ws.session.id, branch_session);
    assert_eq!(state.entries.len(), 1, "the branch's one changed file");
    assert_eq!(focused_path(&state), Some(PRICING));
    // What was stored while the switches were on their way is listed.
    assert_eq!(state.all_comments[0].state, CommentState::Resolved);

    // The worker is on the branch too: what it lists and loads next is the branch review, and
    // a mark goes into the branch's session.
    state.toggle_focused_file_reviewed();
    state.settle();
    let ws = state.workspace.as_ref().unwrap();
    assert_eq!(ws.context.branch_name, "main");
    assert_eq!(ws.session.id, branch_session);
    assert_eq!(state.entries.len(), 1);
    assert_eq!(status_of(&state, PRICING), DerivedStatus::Reviewed);
    assert_eq!(ws.store.list_file_reviews(branch_session).unwrap().len(), 1);
    let focused = state.focused.as_ref().unwrap();
    assert_eq!(
        focused.blobs.new_text, "// local work in progress\n",
        "the file in the pane is the branch's working tree, not the pull request's commit"
    );
}

#[test]
fn a_switch_to_another_review_drops_the_file_that_was_asked_for_meanwhile() {
    let fx = create_fixture();
    let (mut state, key) = background_state_with_a_fetched_pull_request(&fx);
    // Full context is on in the review that is left.
    state.toggle_full_context();
    state.settle();
    assert!(state.diff_opts.expand_all_context);

    state.set_target(key.target());
    // Asked for while the switch is on its way: a file view of the review being left.
    state.open_repo_file(PRICING, true);
    assert_eq!(state.outstanding_requests(), 1);
    state.settle();

    // The pull request's first file is shown as a diff, with its own context settings.
    assert_eq!(state.config.target, key.target());
    assert_eq!(state.entries.len(), 2);
    assert_eq!(state.main_view_mode, crate::MainViewMode::Diff);
    assert!(state.source_view.is_none());
    assert!(state.shows_selected_file());
    assert!(!state.diff_opts.expand_all_context);
    assert!(state.diff_opts.expanded_gaps.is_empty());
}

/// A fixture whose only uncommitted change is one line in the middle of a long file, so its
/// diff hides most of the file unless the whole context is asked for.
fn create_hidden_context_fixture() -> Fixture {
    let fx = create_fixture();
    let repo = &fx.config.repo_path;
    let long = |changed: bool| {
        let mut text = String::new();
        for i in 0..300 {
            if i == 150 && changed {
                text.push_str("pub const CHANGED: u32 = 1;\n");
            } else {
                text.push_str(&format!("pub const LINE_{i}: u32 = {i};\n"));
            }
        }
        text
    };
    std::fs::write(repo.join("src/long.rs"), long(false)).unwrap();
    for args in [
        vec!["add", "."],
        vec![
            "-c",
            "user.name=Reviewer",
            "-c",
            "user.email=reviewer@example.com",
            "commit",
            "-m",
            "add a long file",
        ],
    ] {
        let out = Command::new("git")
            .args(&args)
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    }
    std::fs::write(repo.join("src/long.rs"), long(true)).unwrap();
    fx
}

#[test]
fn a_target_switch_loads_its_file_without_the_context_expanded_before() {
    let fx = create_hidden_context_fixture();
    for background in [false, true] {
        let mut state = AppState::from_config(fx.config.clone(), false);
        if background {
            state = state.load_in_background();
        }
        state.toggle_full_context();
        state.settle();
        assert!(state.diff_opts.expand_all_context);

        // Only the uncommitted change: the one line in the long file.
        state.set_target(DiffTarget::UncommittedOnly);
        state.settle();
        assert_eq!(state.entries.len(), 1);
        assert!(!state.diff_opts.expand_all_context);
        let focused = state.focused.as_ref().unwrap();
        assert_eq!(focused.stat.path, "src/long.rs");
        let rows: usize = focused.diff.hunks.iter().map(|h| h.lines.len()).sum();
        assert!(
            rows < 40,
            "the file was loaded with collapsed context, not all {} lines: {rows} rows \
             (background: {background})",
            focused.diff.total_new_lines
        );
    }
}

#[test]
fn toggling_diff_and_source_twice_before_the_answer_goes_back() {
    let fx = create_fixture();
    let mut state = background_state(&fx);

    state.toggle_diff_source_mode();
    assert_eq!(
        state.pending_load().map(|l| l.view),
        Some(crate::MainViewMode::Source)
    );
    state.toggle_diff_source_mode();
    assert_eq!(
        state.pending_load().map(|l| l.view),
        Some(crate::MainViewMode::Diff)
    );
    state.settle();
    assert_eq!(state.main_view_mode, crate::MainViewMode::Diff);
    assert_eq!(state.shown_path(), Some(PRICING));

    // One press, answered, is the source.
    state.toggle_diff_source_mode();
    state.settle();
    assert_eq!(state.main_view_mode, crate::MainViewMode::Source);
}

#[test]
fn a_published_comment_is_not_taken_to_github_while_the_review_reloads() {
    use glintdiff_core::thread_actions::ThreadAction;

    let fx = create_fixture();
    let mut state = background_state(&fx);
    let cid = store_file_comment(&state, PRICING, "Round the totals");
    {
        let ws = state.workspace.as_ref().unwrap();
        let comments = ws.store.list_comments(ws.session.id, None).unwrap();
        let comment = comments.iter().find(|c| c.id == cid).unwrap();
        ws.store
            .mark_comments_published(
                &[comment.into()],
                "https://github.com/acme/platform/pull/7#pullrequestreview-55",
            )
            .unwrap();
        state.all_comments = ws.store.list_comments(ws.session.id, None).unwrap();
    }

    state.reload_repo();
    assert!(state.is_reloading());
    state.reply_to_published(cid);
    assert!(state.thread_dialog.is_none());
    assert_eq!(
        state.status_message.as_deref(),
        Some("The review is being reloaded. Change the thread when it is done.")
    );
    state.follow_published_comment(cid, ThreadAction::Resolve);
    assert!(state.thread_dialog.is_none());
    assert_eq!(
        state.status_message.as_deref(),
        Some(
            "Done here. The review is being reloaded: do it again when it is done to do the \
             same on GitHub."
        )
    );
}

#[test]
fn the_change_list_asked_for_during_a_reload_comes_with_the_reload() {
    let fx = create_fixture();
    let mut state = background_state(&fx);

    state.reload_repo();
    assert!(state.is_reloading());
    // Something was stored while the reload is on its way (an assistant turn ended): the
    // list is asked for again, as a reload, and the first answer is the overtaken one.
    state.refresh_entries();
    assert_eq!(state.outstanding_requests(), 2);
    assert!(state.apply_next_answer());
    assert!(state.is_reloading(), "the overtaken answer ends nothing");
    assert_ne!(
        state.status_message.as_deref(),
        Some("Reloaded repository.")
    );
    assert!(state.apply_next_answer());
    assert!(!state.is_reloading());
    assert_eq!(
        state.status_message.as_deref(),
        Some("Reloaded repository.")
    );
    state.settle();
    assert!(state.shows_selected_file());

    // While a reload is on its way the publish dialog does not open: its answer could close
    // it with what was typed.
    state.external.pull_request = Some(sample_pull_request());
    state.reload_repo();
    state.open_publish_modal();
    assert!(!state.publish_open);
    assert_eq!(
        state.status_message.as_deref(),
        Some("The review is being reloaded. Publish when it is done.")
    );
    state.settle();

    // Nor does the composer open on a comment to edit.
    let id = {
        let ws = state.workspace.as_ref().unwrap();
        ws.store
            .add_comment(&NewComment {
                session_id: ws.session.id,
                path: None,
                anchor_kind: AnchorKind::Branch,
                side: DiffSide::New,
                start_line: None,
                end_line: None,
                hunk_hash: None,
                label: "comment".into(),
                blocking: false,
                body: "Looks good.".into(),
                snippet: None,
            })
            .unwrap()
            .id
    };
    state.refresh_entries();
    state.settle();
    state.reload_repo();
    state.open_comment_editor(id);
    assert!(!state.composer_open);
    assert_eq!(
        state.status_message.as_deref(),
        Some("The review is being reloaded. Edit the comment when it is done.")
    );
    state.settle();
    state.open_comment_editor(id);
    assert!(state.composer_open);
}

#[test]
fn a_worker_that_stops_leaves_the_review_on_screen_and_says_so() {
    let fx = create_fixture();
    let mut state = background_state(&fx);

    // A worker that cannot open its repository ends at once.
    let nowhere = tempfile::tempdir().unwrap();
    state.replace_worker(nowhere.path().to_path_buf());
    state.select_file(PRICING_TEST);
    state.reload_repo();
    state.sync_external();
    while state.is_loading() {
        state.poll_worker();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }

    // Nothing waits any more, and what was on screen is still there.
    assert!(
        state
            .status_message
            .as_deref()
            .unwrap()
            .starts_with("Repository work stopped"),
        "{:?}",
        state.status_message
    );
    assert!(state.pending_load().is_none());
    assert!(!state.is_reloading() && !state.is_syncing_external());
    assert_eq!(focused_path(&state), Some(PRICING));
    assert_eq!(state.entries.len(), 2);

    // A switch does not claim to have happened, and a pull request prompt is not left waiting.
    state.open_pr.fetching = Some("#7".into());
    state.set_target(DiffTarget::CommittedOnly);
    assert_eq!(state.config.target, DiffTarget::BranchAndWorkingTree);
    assert!(state.open_pr.fetching.is_none());
    assert_eq!(
        state.status_message.as_deref(),
        Some("Repository work has stopped. Restart GlintDiff to switch or reload.")
    );
    // Asking for a file asks nobody.
    state.select_file(PRICING_TEST);
    assert!(!state.is_loading());
    assert!(state.pending_load().is_none());
}

#[test]
fn the_wait_for_a_quick_answer_is_a_fraction_of_a_frame() {
    // The frame that follows an input may wait this long for the worker. Half a frame at
    // 60 Hz is the most that leaves room to build the frame.
    assert!(crate::worker::SAME_FRAME_WAIT <= std::time::Duration::from_millis(8));

    // A worker that is busy is not waited for: the request behind the first one arms nothing.
    let fx = create_fixture();
    let mut state = background_state(&fx);
    state.select_file(PRICING_TEST);
    state.settle();
    state.select_file(PRICING);
    state.select_file(PRICING_TEST);
    let started = std::time::Instant::now();
    while state.is_loading() {
        state.poll_worker();
    }
    assert_eq!(focused_path(&state), Some(PRICING_TEST));
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
}

#[test]
fn a_submodule_row_is_answered_by_the_worker_like_a_file() {
    use crate::submodule_ui::POINTER_CARD_KEY;

    let fx = create_submodule_fixture();
    let mut rt = runtime(
        AppState::from_config(fx.config.clone(), false).load_in_background(),
        true,
    );
    assert_eq!(rt.state.shown_path(), Some("src/lib.rs"));

    // A pointer row has no file behind it, but it is loaded the same way: the selection
    // moves, the pane waits, and the answer puts the pointer's body in it.
    rt.update(|s, _| s.select_file("vendor/dep"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.selected_path.as_deref(), Some("vendor/dep"));
    assert_eq!(
        rt.state.pending_load().map(|l| l.path.as_str()),
        Some("vendor/dep")
    );
    assert!(!rt.state.shows_submodule_pointer());
    // While it is on its way there is no source of it to switch to, and the pane's file
    // keeps its view.
    rt.update(|s, _| s.toggle_diff_source_mode());
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("A submodule has no file to show: only its pointer changed.")
    );
    assert_eq!(rt.state.outstanding_requests(), 1);

    rt.update(|s, _| s.settle());
    rt.frame(1.0 / 60.0);
    assert!(rt.state.pending_load().is_none());
    assert!(rt.state.shows_submodule_pointer());
    assert!(rt.state.shows_selected_file());
    assert!(rt.find(POINTER_CARD_KEY).is_some());
    assert!(rt.find(crate::views::LOADING_LABEL_KEY).is_none());

    // And back to a file.
    rt.update(|s, _| s.select_file("src/lib.rs"));
    rt.update(|s, _| s.settle());
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.shows_submodule_pointer());
    assert_eq!(focused_path(&rt.state), Some("src/lib.rs"));
}

// ---- The first frame before the change list, and stats that arrive later --------------------

/// The state as the window starts with it: the worker has been asked for the change list
/// and nothing was waited for.
fn starting_state(fx: &Fixture) -> AppState {
    AppState::from_config_with_app_config_in_background(
        fx.config.clone(),
        glintdiff_core::config::AppConfig::default(),
        glintdiff_core::theme::ThemeRegistry::builtin(),
        false,
    )
}

fn frame_texts(rt: &Runtime<AppState>) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.text)
        .collect()
}

fn entry_paths(state: &AppState) -> Vec<String> {
    state.entries.iter().map(|e| e.stat.path.clone()).collect()
}

#[test]
fn the_window_draws_before_the_change_list_and_stats_fill_in_place() {
    let fx = create_fixture();
    let state = starting_state(&fx);

    // Nothing was listed, diffed or highlighted to get here: the first frame says so.
    assert!(state.startup_error.is_none());
    assert!(state.is_listing_changes());
    assert!(state.entries.is_empty() && state.focused.is_none());
    assert_eq!(state.outstanding_requests(), 1);
    let mut rt = window_runtime(state);
    rt.poll = None;
    rt.frame(0.0);
    let texts = frame_texts(&rt);
    assert!(texts.iter().any(|t| t == "Listing changes..."), "{texts:?}");
    assert!(!texts.iter().any(|t| t.contains("pricing")));

    // The list arrives: every row, with a mark where its line counts will be. Its first
    // file and the stats are asked for.
    rt.update(|s, _| assert!(s.apply_next_answer()));
    assert!(!rt.state.is_listing_changes());
    assert!(rt.state.summary.pending_stats > 0);
    assert!(rt.state.entries.iter().all(|e| e.stat.stats_pending));
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING));
    assert_eq!(rt.state.outstanding_requests(), 3);
    let listed = entry_paths(&rt.state);
    let order = rt.state.ordered_visible_paths();
    rt.frame(0.016);
    let texts = frame_texts(&rt);
    assert!(texts.iter().any(|t| t == "…"), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "Listing changes..."));
    assert!(
        !texts
            .iter()
            .any(|t| t.starts_with('+') && t[1..].parse::<u32>().is_ok())
    );

    // The file, then the stats, then the worktrees. No row moves, appears or disappears.
    rt.update(|s, _| assert!(s.apply_next_answer()));
    assert_eq!(focused_path(&rt.state), Some(PRICING));
    rt.update(|s, _| s.settle());
    assert_eq!(rt.state.summary.pending_stats, 0);
    assert!(rt.state.entries.iter().all(|e| !e.stat.stats_pending));
    assert_eq!(entry_paths(&rt.state), listed);
    assert_eq!(rt.state.ordered_visible_paths(), order);
    rt.frame(0.032);
    assert!(!frame_texts(&rt).iter().any(|t| t == "…"));

    // What the window has now is what a start that waited for everything has.
    let waited = AppState::from_config(fx.config.clone(), false);
    assert_eq!(rt.state.entries.len(), waited.entries.len());
    for (a, b) in rt.state.entries.iter().zip(&waited.entries) {
        assert_eq!(a.stat, b.stat);
        assert_eq!(a.status, b.status);
        assert_eq!(a.effective_bucket, b.effective_bucket);
    }
    assert_eq!(rt.state.summary, waited.summary);
    assert_eq!(rt.state.shown_path(), waited.shown_path());
}

#[test]
fn the_order_by_size_of_change_is_settled_once_when_all_stats_arrive_in_the_desktop_app() {
    let fx = create_fixture();
    let mut state = starting_state(&fx);
    state.nav_mode = crate::NavViewMode::FlatChurn;
    assert!(state.apply_next_answer(), "the change list");
    assert!(state.summary.pending_stats > 0);

    // While stats are on their way the rows are in path order, whatever has arrived.
    let mut by_path = entry_paths(&state);
    by_path.sort();
    assert_eq!(state.ordered_visible_paths(), by_path);
    assert!(state.apply_next_answer(), "the first file");
    assert_eq!(state.ordered_visible_paths(), by_path);

    state.settle();
    assert_eq!(state.summary.pending_stats, 0);
    let churn = |path: &str| {
        let stat = &state
            .entries
            .iter()
            .find(|e| e.stat.path == path)
            .unwrap()
            .stat;
        stat.additions + stat.deletions
    };
    let settled = state.ordered_visible_paths();
    assert!(
        settled.windows(2).all(|w| churn(&w[0]) >= churn(&w[1])),
        "{settled:?}"
    );
    assert_ne!(
        settled, by_path,
        "the fixture's largest change is not first by path"
    );
}

#[test]
fn a_list_that_is_asked_for_again_gets_its_stats_again() {
    let fx = create_fixture();
    let mut state = starting_state(&fx);
    assert!(state.apply_next_answer(), "the change list");
    let pending = state.summary.pending_stats;
    assert!(pending > 0);

    // The review is listed again (a file was marked, say) while the stats of the first list
    // are on their way. They still belong to the list on screen and fill it in.
    state.refresh_entries();
    assert!(state.apply_next_answer(), "the first file");
    assert!(state.apply_next_answer(), "the stats of the first list");
    // The worktrees come after both: the badge never delays the diff.
    assert!(state.apply_next_answer(), "the worktrees");
    assert_eq!(state.summary.pending_stats, 0);

    // The new list arrives without stats again, and asks for them again.
    assert!(state.apply_next_answer(), "the second list");
    assert_eq!(state.summary.pending_stats, pending);
    assert!(state.is_loading());
    state.settle();
    assert_eq!(state.summary.pending_stats, 0);
    assert!(!state.is_loading());
}

#[test]
fn scenes_show_the_start_and_the_list_before_its_stats() {
    let fx = create_fixture();
    let scene = |name: &str| {
        let mut state = AppState::from_config(fx.config.clone(), false);
        let apply = crate::SCENES
            .iter()
            .find(|(scene, _)| *scene == name)
            .unwrap_or_else(|| panic!("no scene {name}"))
            .1;
        apply(&mut state);
        let mut rt = window_runtime(state);
        rt.frame(0.0);
        frame_texts(&rt)
    };
    let starting = scene("starting");
    assert!(
        starting.iter().any(|t| t == "Listing changes..."),
        "{starting:?}"
    );
    let pending = scene("stats-pending");
    assert!(pending.iter().any(|t| t == "…"), "{pending:?}");
    assert!(pending.iter().any(|t| t.contains("pricing")));
}

#[test]
fn a_list_loaded_again_keeps_its_line_counts_on_screen_in_the_desktop_app() {
    let fx = create_fixture();
    let mut rt = window_runtime(background_state(&fx));
    rt.poll = None;
    rt.frame(0.0);
    let settled = frame_texts(&rt);
    assert!(!settled.iter().any(|t| t == "…"));
    let counts = |texts: &[String]| -> Vec<String> {
        texts
            .iter()
            .filter(|t| {
                t.len() > 1
                    && (t.starts_with('+') || t.starts_with('-'))
                    && t[1..].parse::<u32>().is_ok()
            })
            .cloned()
            .collect()
    };
    assert!(!counts(&settled).is_empty(), "{settled:?}");

    // The list is loaded again, as after every mark and comment. Its rows arrive without
    // stats again, and keep showing what they had: nothing blinks to a placeholder.
    rt.update(|s, _| {
        s.refresh_entries();
        assert!(s.apply_next_answer(), "the change list");
    });
    assert!(rt.state.summary.pending_stats > 0);
    assert!(rt.state.entries.iter().all(|e| e.stat.stats_pending));
    rt.frame(0.016);
    let reloaded = frame_texts(&rt);
    assert!(!reloaded.iter().any(|t| t == "…"), "{reloaded:?}");
    assert_eq!(counts(&reloaded), counts(&settled));

    rt.update(|s, _| s.settle());
    assert_eq!(rt.state.summary.pending_stats, 0);
    rt.frame(0.032);
    assert_eq!(counts(&frame_texts(&rt)), counts(&settled));
}

#[test]
fn the_stats_of_the_rows_in_view_are_asked_for_first() {
    // More rows than one first batch holds, so the order they are asked for in shows.
    let fx = create_rows_fixture(300);
    let mut state = AppState::from_config(fx.config.clone(), false).load_in_background();
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    assert!(state.entries.len() > glintdiff_core::stats_fill::FIRST_STATS_BATCH);
    state.nav_mode = crate::NavViewMode::FlatPath;
    let mut rt = runtime(state, true);
    rt.poll = None;
    settle_frames(&mut rt);

    // The reader is at the end of the navigator: rows far behind the first batch in list
    // order.
    rt.update(|_, tx| tx.scroll_to_instant("nav-scroll", 0.0, 1.0e7));
    settle_frames(&mut rt);
    let in_view: Vec<String> = rt
        .state
        .nav_paths_in_view()
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(in_view.last().map(String::as_str), Some(WIDE));
    // In the order of the list none of them would be in the first batch.
    for path in &in_view {
        let at = rt.state.entries.iter().position(|e| e.stat.path == *path);
        assert!(at.unwrap() >= glintdiff_core::stats_fill::FIRST_STATS_BATCH);
    }

    // The list is loaded again and comes without stats. The first answer with stats has
    // those of the rows in view, although the list has more rows than it brings.
    rt.update(|s, _| {
        s.refresh_entries();
        assert!(s.apply_next_answer(), "the change list");
    });
    let listed = rt.state.summary.pending_stats;
    assert!(listed > glintdiff_core::stats_fill::FIRST_STATS_BATCH);
    rt.update(|s, _| {
        while s.summary.pending_stats == listed {
            assert!(s.apply_next_answer(), "the first stats");
        }
    });
    assert!(
        rt.state.summary.pending_stats > 0,
        "one batch, not the list"
    );
    let pending = |path: &str| {
        let entry = rt.state.entries.iter().find(|e| e.stat.path == path);
        entry.unwrap().stat.stats_pending
    };
    for path in &in_view {
        assert!(!pending(path), "{path} is in view and still waits");
    }

    rt.update(|s, _| s.settle());
    assert_eq!(rt.state.summary.pending_stats, 0);
}

#[test]
fn the_palette_shows_line_counts_when_they_have_arrived() {
    let fx = create_fixture();
    let mut rt = window_runtime(starting_state(&fx));
    rt.poll = None;
    rt.update(|s, _| {
        assert!(s.apply_next_answer(), "the change list");
        s.open_palette();
    });
    rt.frame(0.0);
    let hints = |rt: &Runtime<AppState>| -> Vec<String> {
        frame_texts(rt)
            .into_iter()
            .filter(|t| t.starts_with("M ") || t.starts_with("A "))
            .collect()
    };
    let before = hints(&rt);
    assert!(before.iter().any(|t| t.ends_with('…')), "{before:?}");
    assert!(!before.iter().any(|t| t.contains('+')), "{before:?}");

    // The stats arrive while the palette is open: its entries are built again.
    rt.update(|s, _| s.settle());
    rt.frame(0.016);
    let after = hints(&rt);
    assert!(!after.iter().any(|t| t.ends_with('…')), "{after:?}");
    assert!(after.iter().any(|t| t.contains('+')), "{after:?}");
}

#[test]
fn a_reload_keeps_the_order_by_size_of_change_until_the_new_counts_are_in() {
    let fx = create_fixture();
    let mut state = background_state(&fx);
    state.nav_mode = crate::NavViewMode::FlatChurn;
    let before = state.ordered_visible_paths();
    let last = before.last().cloned().expect("the fixture has files");
    assert_ne!(before[0], last);

    // The smallest change becomes the largest, and the list is loaded again.
    let grown: String = (0..400).map(|i| format!("line {i}\n")).collect();
    std::fs::write(fx.config.repo_path.join(&last), grown).unwrap();
    state.refresh_entries();
    assert!(state.apply_next_answer(), "the change list");
    assert!(state.summary.pending_stats > 0);

    // Its rows keep the counts they had, and the places those counts gave them.
    assert_eq!(state.ordered_visible_paths(), before);

    // With every count in, the order is settled once.
    state.settle();
    assert_eq!(state.summary.pending_stats, 0);
    assert_eq!(state.ordered_visible_paths()[0], last);
}

// ----- Keyboard focus of the panes and the cursor of the main pane -------------------------

use crate::focus_ui::{
    MAIN_PANE_EMPTY_KEY, MAIN_PANE_KEY, NAV_PANE_KEY, NavHeading, SIDE_PANEL_KEY,
};

/// The colour the focus ring and the cursor mark are drawn in.
fn focus_colour(rt: &Runtime<AppState>) -> rune::Color {
    crate::theme::GuiTheme::from_core(&rt.state.resolved_theme(true)).border_focus
}

/// The panes drawn with the focus ring.
fn ringed_panes(rt: &Runtime<AppState>) -> Vec<String> {
    let ring = focus_colour(rt);
    let panes = [
        NAV_PANE_KEY,
        MAIN_PANE_KEY,
        MAIN_PANE_EMPTY_KEY,
        SIDE_PANEL_KEY,
    ];
    let elements = rt.elements();
    elements
        .iter()
        .filter(|e| {
            !e.exiting
                && e.key.as_deref() == Some(crate::focus_ui::PANE_RING_KEY)
                && e.border_color == Some(ring)
        })
        .filter_map(|ring| elements[ring.parent?].key.clone())
        .filter(|key| panes.contains(&key.as_str()))
        .collect()
}

/// The key of the element Rune's own focus is on.
fn rune_focus(rt: &Runtime<AppState>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused && !e.exiting)
        .and_then(|e| e.key)
}

/// Keys of the line elements drawn with the cursor mark, at full strength or dimmed.
fn marked_lines(rt: &Runtime<AppState>) -> Vec<String> {
    let ring = focus_colour(rt);
    let marks = [Some(ring), Some(ring.alpha(0.5))];
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting && marks.contains(&e.border_color))
        .filter_map(|e| e.key)
        .filter(|key| key.starts_with("diff-line-") || key.starts_with("source-line-"))
        .collect()
}

/// The element of the line the cursor is on: a line of the diff in `layout`, or of the
/// Source view.
fn cursor_element(rt: &Runtime<AppState>, layout: Option<DiffLayoutMode>) -> String {
    let (side, line) = cursor_line(rt).expect("the main pane has a cursor");
    match layout {
        Some(layout) => crate::diff_line_element_key(layout, side, line),
        None => crate::source_line_element_key(line),
    }
}

/// The cursor line is drawn with the mark, and nothing outside its row is.
fn assert_cursor_is_marked(rt: &Runtime<AppState>, layout: Option<DiffLayoutMode>) {
    let key = cursor_element(rt, layout);
    let marked = marked_lines(rt);
    assert!(marked.contains(&key), "{key} is not marked: {marked:?}");
    let top = rect_of_key(rt, &key)[1];
    for other in &marked {
        assert_eq!(
            rect_of_key(rt, other)[1],
            top,
            "{other} is marked and is not in the row of {key}"
        );
    }
    assert!(marked.len() <= 2, "{marked:?}");
}

/// Frames until the lists have their rows and the colours a key or a click changed are at
/// rest: the focus ring fades from one pane to the next.
fn rest(rt: &mut Runtime<AppState>) {
    settle_frames(rt);
    for _ in 0..8 {
        rt.frame(0.1);
    }
}

/// A key as the window delivers it, and the frames that show what it did.
fn press(rt: &mut Runtime<AppState>, key: Key, mods: Mods) {
    window_key(rt, key, mods);
    rest(rt);
}

fn text_key(rt: &mut Runtime<AppState>, text: &str) {
    press(rt, Key::Text(text.into()), plain());
}

/// A window on `path` of the rows fixture in `layout`, with the keyboard in the main pane.
fn diff_pane_runtime(fx: &Fixture, path: &str, layout: DiffLayoutMode) -> Runtime<AppState> {
    let mut state = AppState::from_config(fx.config.clone(), false);
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    state.diff_layout = layout;
    state.select_file(path);
    state.focus = FocusPane::Diff;
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    rt
}

fn main_offset(rt: &Runtime<AppState>) -> f32 {
    rt.state.preview.text_scroll_offset()
}

#[test]
fn tab_cycles_the_keyboard_through_the_panes_that_show() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::Comments;
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);

    // The file navigator has the keyboard from the start, before a key or a click.
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    assert_eq!(ringed_panes(&rt), [NAV_PANE_KEY]);

    // Each pane is named for assistive technology.
    assert_eq!(accessible(&rt, NAV_PANE_KEY).1, "File navigator");
    assert_eq!(accessible(&rt, MAIN_PANE_KEY).1, "Diff");
    assert_eq!(accessible(&rt, SIDE_PANEL_KEY).1, "Side panel");

    // `Tab`: navigator, main pane, side panel and round again. Rune's focus goes along, so
    // the pane is what assistive technology hears as focused.
    let offset = main_offset(&rt);
    let steps = [
        (plain(), FocusPane::Diff, MAIN_PANE_KEY),
        (plain(), FocusPane::Inspector, SIDE_PANEL_KEY),
        (plain(), FocusPane::Files, NAV_PANE_KEY),
        (shift(), FocusPane::Inspector, SIDE_PANEL_KEY),
        (shift(), FocusPane::Diff, MAIN_PANE_KEY),
        (shift(), FocusPane::Files, NAV_PANE_KEY),
    ];
    for (mods, pane, key) in steps {
        press(&mut rt, Key::Tab, mods);
        assert_eq!(rt.state.focused_pane(), pane);
        assert_eq!(ringed_panes(&rt), [key], "the ring is around {pane:?} only");
        assert_eq!(rune_focus(&rt).as_deref(), Some(key));
        assert_eq!(main_offset(&rt), offset, "moving the focus scrolls nothing");
        assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING));
    }

    // On the AST Symbols tab the list is the control that takes the keyboard.
    rt.update(|s, _| s.inspector_tab = crate::InspectorTab::AstSymbols);
    rt.frame(1.0 / 60.0);
    press(&mut rt, Key::Tab, shift());
    assert_eq!(rt.state.focused_pane(), FocusPane::Inspector);
    assert_eq!(
        rune_focus(&rt).as_deref(),
        Some(crate::symbols_ui::SYMBOL_LIST_KEY)
    );
    assert_eq!(ringed_panes(&rt), [SIDE_PANEL_KEY]);
    // And `Tab` leaves it for the next pane, like any other.
    press(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    press(&mut rt, Key::Tab, shift());
    assert_eq!(rt.state.focused_pane(), FocusPane::Inspector);

    // A pane that is hidden while it has the keyboard hands it to the main pane, and does
    // not take it back when it shows again.
    text_key(&mut rt, "i");
    assert!(!rt.state.inspector_open);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    assert_eq!(ringed_panes(&rt), [MAIN_PANE_KEY]);
    text_key(&mut rt, "i");
    assert!(rt.state.inspector_open);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);

    // A hidden pane is skipped, both ways.
    text_key(&mut rt, "i");
    press(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    press(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    press(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    press(&mut rt, Key::Tab, shift());
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    press(&mut rt, Key::Tab, shift());
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);

    // With both side panes hidden the main pane keeps the keyboard.
    text_key(&mut rt, "b");
    assert!(!rt.state.nav_open);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    for mods in [plain(), shift()] {
        press(&mut rt, Key::Tab, mods);
        assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
        assert_eq!(ringed_panes(&rt), [MAIN_PANE_KEY]);
    }

    // The title bar icons hide a pane like the keys do.
    text_key(&mut rt, "b");
    press(&mut rt, Key::Tab, shift());
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    rt.update(|s, _| crate::panel_toggle::SidePanel::Navigator.toggle(s));
    rest(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    assert_eq!(
        rt.state.focus,
        FocusPane::Diff,
        "for good, not only while hidden"
    );
}

#[test]
fn a_click_in_a_pane_gives_it_the_keyboard() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::Comments;
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);

    // A click on a line makes it the cursor line and gives the main pane the keyboard.
    let line = crate::diff_line_element_key(DiffLayoutMode::SideBySide, DiffSide::New, 3);
    click(&mut rt, &line);
    rest(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    assert_eq!(ringed_panes(&rt), [MAIN_PANE_KEY]);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 3)));
    assert_cursor_is_marked(&rt, Some(DiffLayoutMode::SideBySide));

    // A click on a control of the side panel: the control does what it does, and the panel
    // has the keyboard.
    click(&mut rt, "tab-pr-jira");
    rest(&mut rt);
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::PrAndIssues);
    assert_eq!(rt.state.focused_pane(), FocusPane::Inspector);
    assert_eq!(ringed_panes(&rt), [SIDE_PANEL_KEY]);

    // A click on a file selects it, and the navigator has the keyboard.
    click(&mut rt, &format!("file-row-{PRICING_TEST}"));
    rest(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING_TEST));
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    assert_eq!(ringed_panes(&rt), [NAV_PANE_KEY]);

    // A click on the header of the main pane, where there is no line.
    click(&mut rt, "diff-file-header");
    rest(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
}

#[test]
fn the_keys_that_move_go_to_the_pane_that_has_the_keyboard() {
    let fx = create_rows_fixture(3);
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.nav_mode = crate::NavViewMode::FlatPath;
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::Comments;
    state.select_file(LONG);
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    let paths = rt.state.ordered_visible_paths();
    let at = paths.iter().position(|p| p == LONG).unwrap();
    assert!(at >= 2 && at + 1 < paths.len(), "{paths:?}");
    let selected = |rt: &Runtime<AppState>| rt.state.selected_path.clone().unwrap();

    // In the navigator `j` / `k` and the arrows go from file to file, and the file the
    // cursor reaches is the one the main pane shows.
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    text_key(&mut rt, "j");
    assert_eq!(selected(&rt), paths[at + 1]);
    assert_eq!(focused_path(&rt.state), Some(paths[at + 1].as_str()));
    press(&mut rt, Key::Up, plain());
    assert_eq!(selected(&rt), paths[at]);
    text_key(&mut rt, "k");
    assert_eq!(selected(&rt), paths[at - 1]);
    press(&mut rt, Key::Down, plain());
    assert_eq!(selected(&rt), LONG);
    assert_eq!(focused_path(&rt.state), Some(LONG));
    let cursor = cursor_line(&rt);
    assert_eq!(cursor, Some((DiffSide::New, 100)));

    // In the main pane the same keys move the cursor line, and the selection stays.
    press(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    for (key, line) in [
        (Key::Text("j".into()), 101),
        (Key::Down, 102),
        (Key::Text("k".into()), 101),
        (Key::Up, 100),
    ] {
        press(&mut rt, key, plain());
        assert_eq!(selected(&rt), LONG);
        assert_eq!(cursor_line(&rt), Some((DiffSide::New, line)));
    }

    // In the side panel they scroll the tab: neither the selection nor the cursor moves.
    press(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.focused_pane(), FocusPane::Inspector);
    for key in [
        Key::Text("j".into()),
        Key::Down,
        Key::Text("k".into()),
        Key::Up,
        Key::Text("G".into()),
        Key::PageDown,
    ] {
        press(&mut rt, key, plain());
        assert_eq!(selected(&rt), LONG);
        assert_eq!(cursor_line(&rt), cursor);
    }

    // `G` and `gg` are the ends of the pane that has the keyboard: here the file list.
    press(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    text_key(&mut rt, "G");
    assert_eq!(selected(&rt), *paths.last().unwrap());
    text_key(&mut rt, "g");
    text_key(&mut rt, "g");
    assert_eq!(selected(&rt), paths[0]);
    // `l` on a file hands the keyboard to the main pane, and `h` there hands it back.
    text_key(&mut rt, "l");
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    assert_eq!(selected(&rt), paths[0]);
    text_key(&mut rt, "h");
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
}

#[test]
fn the_diff_is_read_from_the_keyboard_in_both_layouts() {
    let fx = create_rows_fixture(0);
    for layout in [DiffLayoutMode::SideBySide, DiffLayoutMode::Unified] {
        let mut rt = diff_pane_runtime(&fx, LONG, layout);
        let at = |rt: &Runtime<AppState>| cursor_line(rt).unwrap();
        let shown = |rt: &Runtime<AppState>| {
            row_is_visible(rt, "diff-scroll", &cursor_element(rt, Some(layout)))
        };

        // The cursor starts on the first change and is drawn there.
        assert_eq!(at(&rt), (DiffSide::New, 100), "{layout:?}");
        assert_cursor_is_marked(&rt, Some(layout));

        // One line at a time. Above the added line is the deleted one in the Unified layout,
        // and the line before both in the Split layout, where they share a row.
        text_key(&mut rt, "k");
        match layout {
            DiffLayoutMode::Unified => {
                assert_eq!(at(&rt), (DiffSide::Old, 100));
                assert_cursor_is_marked(&rt, Some(layout));
                text_key(&mut rt, "k");
            }
            DiffLayoutMode::SideBySide => {}
        }
        assert_eq!(at(&rt), (DiffSide::New, 99));
        assert_cursor_is_marked(&rt, Some(layout));

        // The cursor rests on lines only: from the last line of a hunk the next step is
        // the first line of the next hunk, over the gap and the hunk's header.
        rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, 103, None)));
        text_key(&mut rt, "j");
        assert_eq!(at(&rt), (DiffSide::New, 247));
        assert_cursor_is_marked(&rt, Some(layout));
        text_key(&mut rt, "k");
        assert_eq!(at(&rt), (DiffSide::New, 103));

        // `G` is the last line and `gg` the first, and the pane goes with them.
        text_key(&mut rt, "G");
        rest(&mut rt);
        assert_eq!(at(&rt), (DiffSide::New, 803));
        assert!(shown(&rt));
        assert_cursor_is_marked(&rt, Some(layout));
        text_key(&mut rt, "j");
        assert_eq!(at(&rt), (DiffSide::New, 803), "the last line is the end");
        text_key(&mut rt, "g");
        text_key(&mut rt, "g");
        rest(&mut rt);
        assert_eq!(at(&rt), (DiffSide::New, 97));
        assert_eq!(main_offset(&rt), 0.0);
        text_key(&mut rt, "k");
        assert_eq!(at(&rt), (DiffSide::New, 97), "the first line is the end");
        press(&mut rt, Key::End, plain());
        assert_eq!(at(&rt), (DiffSide::New, 803));
        press(&mut rt, Key::Home, plain());
        assert_eq!(at(&rt), (DiffSide::New, 97));

        // With the whole file as context there is far more than a page. Paging moves the
        // cursor with the view: after each key the cursor row is on screen.
        text_key(&mut rt, "F");
        rest(&mut rt);
        assert!(rt.state.diff_opts.expand_all_context);
        assert_eq!(at(&rt), (DiffSide::New, 97), "the cursor stays on its line");
        let mut last = 97;
        for (key, mods) in [
            (Key::PageDown, plain()),
            (Key::Text("d".into()), ctrl()),
            (Key::PageDown, plain()),
            (Key::Command('d'), ctrl()),
        ] {
            press(&mut rt, key, mods);
            rest(&mut rt);
            let (_, line) = at(&rt);
            assert!(line > last + 5, "{layout:?}: {last} -> {line}");
            assert!(shown(&rt), "{layout:?}: line {line} is not in view");
            assert_cursor_is_marked(&rt, Some(layout));
            last = line;
        }
        assert!(main_offset(&rt) > 0.0);
        for (key, mods) in [(Key::PageUp, plain()), (Key::Text("u".into()), ctrl())] {
            press(&mut rt, key, mods);
            rest(&mut rt);
            let (_, line) = at(&rt);
            assert!(line + 5 < last, "{layout:?}: {last} -> {line}");
            assert!(shown(&rt), "{layout:?}: line {line} is not in view");
            last = line;
        }

        // A single step scrolls only as far as it takes to show the row.
        let offset = main_offset(&rt);
        text_key(&mut rt, "j");
        text_key(&mut rt, "k");
        assert_eq!(main_offset(&rt), offset, "the row was in view already");

        text_key(&mut rt, "G");
        rest(&mut rt);
        assert_eq!(at(&rt), (DiffSide::New, LONG_LINES as u32));
        assert!(shown(&rt));
        text_key(&mut rt, "g");
        text_key(&mut rt, "g");
        rest(&mut rt);
        assert_eq!(at(&rt), (DiffSide::New, 1));
        assert_eq!(main_offset(&rt), 0.0);

        // `Enter` and `Space` do nothing in the main pane.
        let before = (at(&rt), rt.state.selected_path.clone(), main_offset(&rt));
        press(&mut rt, Key::Enter, plain());
        text_key(&mut rt, " ");
        assert_eq!(
            (at(&rt), rt.state.selected_path.clone(), main_offset(&rt)),
            before
        );
        assert!(!rt.state.composer_open && !rt.state.palette_open);
    }
}

#[test]
fn n_and_p_go_from_hunk_to_hunk_from_any_pane() {
    let fx = create_rows_fixture(0);
    for layout in [DiffLayoutMode::SideBySide, DiffLayoutMode::Unified] {
        let mut rt = diff_pane_runtime(&fx, LONG, layout);
        let at = |rt: &Runtime<AppState>| cursor_line(rt).unwrap();
        // Five hunks: the three rewritten lines and the two changes of whitespace.
        let firsts = [97, 247, 447, 597, 797];
        assert_eq!(rt.state.focused.as_ref().unwrap().diff.hunks.len(), 5);
        assert_eq!(at(&rt), (DiffSide::New, 100));

        // `p` inside a hunk goes to its first line, and at the first hunk stays there.
        text_key(&mut rt, "p");
        assert_eq!(at(&rt), (DiffSide::New, 97));
        text_key(&mut rt, "p");
        assert_eq!(at(&rt), (DiffSide::New, 97));

        for (hunk, first) in firsts.iter().enumerate().skip(1) {
            text_key(&mut rt, "n");
            rest(&mut rt);
            assert_eq!(at(&rt), (DiffSide::New, *first), "{layout:?}");
            assert_eq!(rt.state.cursor_hunk(), Some(hunk));
            assert!(
                row_is_visible(&rt, "diff-scroll", &cursor_element(&rt, Some(layout))),
                "{layout:?}: hunk {hunk} is not in view"
            );
            assert!(row_is_visible(
                &rt,
                "diff-scroll",
                &format!("hunk-hdr-{hunk}")
            ));
            assert_cursor_is_marked(&rt, Some(layout));
        }
        text_key(&mut rt, "n");
        assert_eq!(at(&rt), (DiffSide::New, 797), "the last hunk is the end");

        // They are keys of the review, not of the pane: with the keyboard in the navigator
        // or in the side panel they still move through the hunks, as in the terminal app.
        rt.update(|s, _| {
            s.inspector_open = true;
            s.inspector_tab = crate::InspectorTab::Comments;
        });
        rt.frame(1.0 / 60.0);
        for pane in [FocusPane::Files, FocusPane::Inspector] {
            rt.update(|s, tx| s.focus_pane(pane, tx));
            rt.frame(1.0 / 60.0);
            text_key(&mut rt, "p");
            assert_eq!(rt.state.focused_pane(), pane);
            assert_eq!(rt.state.selected_path.as_deref(), Some(LONG));
        }
        assert_eq!(at(&rt), (DiffSide::New, 447));
    }
}

#[test]
fn the_marked_row_is_the_one_the_line_actions_act_on() {
    let fx = create_rows_fixture(0);
    for layout in [DiffLayoutMode::SideBySide, DiffLayoutMode::Unified] {
        let mut rt = diff_pane_runtime(&fx, LONG, layout);

        // After a key, a click and a jump the cursor is where the mark is drawn, and a comment
        // lands on that line, on its side, in the hunk `x` marks.
        type Step = Box<dyn Fn(&mut Runtime<AppState>)>;
        let moves: [(&str, Step); 3] = [
            ("key", Box::new(|rt| text_key(rt, "n"))),
            (
                "click",
                Box::new(move |rt| {
                    let key = crate::diff_line_element_key(layout, DiffSide::New, 449);
                    click(rt, &key);
                    rest(rt);
                }),
            ),
            (
                "jump",
                Box::new(|rt| {
                    rt.update(|s, tx| {
                        s.navigate_to_target(LONG.into(), 600, DiffSide::New, true, Some(tx));
                    });
                    rest(rt);
                }),
            ),
        ];
        let expected = [(247, 1), (449, 2), (600, 3)];
        for ((how, act), (line, hunk)) in moves.iter().zip(expected) {
            act(&mut rt);
            rest(&mut rt);
            assert_eq!(cursor_line(&rt), Some((DiffSide::New, line)), "{how}");
            assert_cursor_is_marked(&rt, Some(layout));
            assert_eq!(rt.state.cursor_hunk(), Some(hunk), "{how}");
            // What `gd`, `K` and `e` start from is the same line.
            let origin = rt.state.current_jump_location().unwrap();
            assert_eq!((origin.side, origin.line), (DiffSide::New, line), "{how}");

            text_key(&mut rt, "c");
            assert!(rt.state.composer_open, "{how}");
            assert_eq!(rt.state.composer_line, Some(line), "{how}");
            assert_eq!(rt.state.composer_side, DiffSide::New, "{how}");
            let hash = rt.state.focused.as_ref().unwrap().diff.hunks[hunk]
                .hunk_hash
                .clone();
            assert_eq!(rt.state.composer_hunk_hash.as_deref(), Some(hash.as_str()));
            assert!(
                drawn_text(&rt).contains(&format!("{LONG}:{line}")),
                "{how}: the composer names the line"
            );
            press(&mut rt, Key::Escape, plain());
            assert!(!rt.state.composer_open);

            text_key(&mut rt, "x");
            rest(&mut rt);
            let reviewed: Vec<usize> = rt
                .state
                .focused
                .as_ref()
                .unwrap()
                .hunk_statuses
                .iter()
                .enumerate()
                .filter(|(_, status)| **status == glintdiff_core::store::DerivedStatus::Reviewed)
                .map(|(index, _)| index)
                .collect();
            assert_eq!(reviewed, [hunk], "{how}: x marks the cursor's hunk");
            // The diff was computed again for the new status: the cursor is on its line.
            assert_eq!(cursor_line(&rt), Some((DiffSide::New, line)), "{how}");
            assert_cursor_is_marked(&rt, Some(layout));
            text_key(&mut rt, "x");
            rest(&mut rt);
        }
    }
}

#[test]
fn x_and_capital_x_mark_the_hunk_under_the_cursor() {
    use glintdiff_core::store::DerivedStatus;

    let fx = create_rows_fixture(0);
    let mut rt = diff_pane_runtime(&fx, LONG, DiffLayoutMode::SideBySide);
    let statuses =
        |rt: &Runtime<AppState>| rt.state.focused.as_ref().unwrap().hunk_statuses.clone();
    let unreviewed = vec![DerivedStatus::Unreviewed; 5];
    assert_eq!(statuses(&rt), unreviewed);

    // The cursor is in the third hunk: `x` marks that one, not the first.
    text_key(&mut rt, "n");
    text_key(&mut rt, "n");
    text_key(&mut rt, "j");
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 448)));
    text_key(&mut rt, "x");
    rest(&mut rt);
    let mut expected = unreviewed.clone();
    expected[2] = DerivedStatus::Reviewed;
    assert_eq!(statuses(&rt), expected);
    assert_eq!(rt.state.cursor_hunk_status(), Some(DerivedStatus::Reviewed));
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 448)));

    // `X` flags the hunk under the cursor, as in the terminal app.
    text_key(&mut rt, "n");
    press(&mut rt, Key::Text("X".into()), shift());
    rest(&mut rt);
    expected[3] = DerivedStatus::Flagged;
    assert_eq!(statuses(&rt), expected);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 597)));

    // `x` again takes the mark back.
    text_key(&mut rt, "p");
    text_key(&mut rt, "x");
    rest(&mut rt);
    expected[2] = DerivedStatus::Unreviewed;
    assert_eq!(statuses(&rt), expected);

    // `E` shows more of what is hidden above the cursor's hunk; the cursor stays on its line.
    let hidden = rt.state.focused.as_ref().unwrap().diff.hunks[2].hidden_before;
    assert!(hidden > 20);
    text_key(&mut rt, "E");
    rest(&mut rt);
    assert_eq!(
        rt.state.focused.as_ref().unwrap().diff.hunks[2].hidden_before,
        hidden - 20
    );
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 447)));
    assert_cursor_is_marked(&rt, Some(DiffLayoutMode::SideBySide));

    // In the Source view there are no hunks to mark, and the key says so.
    text_key(&mut rt, "o");
    rest(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    rt.update(|s, _| s.status_message = None);
    text_key(&mut rt, "x");
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Hunks are marked in the Diff view.")
    );
}

#[test]
fn the_cursor_stays_on_its_line_through_a_reload_and_starts_over_in_another_file() {
    let fx = create_rows_fixture(0);
    let mut rt = diff_pane_runtime(&fx, LONG, DiffLayoutMode::Unified);

    // The deleted line of the second rewritten line: a line of the old side.
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::Old, 450, None)));
    rest(&mut rt);
    assert_cursor_is_marked(&rt, Some(DiffLayoutMode::Unified));

    // Reloading, and switching the layout, leave it there.
    text_key(&mut rt, "r");
    rest(&mut rt);
    assert_eq!(cursor_line(&rt), Some((DiffSide::Old, 450)));
    text_key(&mut rt, "s");
    rest(&mut rt);
    assert_eq!(rt.state.diff_layout, DiffLayoutMode::SideBySide);
    assert_eq!(cursor_line(&rt), Some((DiffSide::Old, 450)));
    assert_cursor_is_marked(&rt, Some(DiffLayoutMode::SideBySide));

    // A line that the diff no longer shows hands the cursor to the nearest line that it
    // does: without whitespace changes the hunk around line 250 is gone.
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, 249, None)));
    text_key(&mut rt, "w");
    rest(&mut rt);
    assert_eq!(rt.state.focused.as_ref().unwrap().diff.hunks.len(), 3);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 447)));
    assert_cursor_is_marked(&rt, Some(DiffLayoutMode::SideBySide));

    // Another file: the cursor starts on its first change, at the top of the pane.
    rt.update(|s, _| s.select_file(HUNKS));
    rest(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(HUNKS));
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 200)));
    assert_eq!(main_offset(&rt), 0.0);
    assert_cursor_is_marked(&rt, Some(DiffLayoutMode::SideBySide));
}

#[test]
fn keys_on_the_cursor_row_are_refused_while_the_pane_shows_something_else() {
    use glintdiff_core::store::DerivedStatus;

    let fx = create_rows_fixture(0);
    let mut state = AppState::from_config(fx.config.clone(), false).load_in_background();
    state.select_file(LONG);
    state.settle();
    state.focus = FocusPane::Diff;
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    let nothing_marked = |rt: &Runtime<AppState>| {
        rt.state
            .focused
            .as_ref()
            .unwrap()
            .hunk_statuses
            .iter()
            .all(|status| *status == DerivedStatus::Unreviewed)
    };

    // Another file is selected and on its way: the pane still shows the long file, and its
    // cursor row is not a row of the selected file.
    rt.update(|s, _| s.select_file(HUNKS));
    assert_eq!(focused_path(&rt.state), Some(LONG));
    for key in ["x", "X", "c", "E", "K"] {
        rt.update(|s, _| s.status_message = None);
        let ev = KeyEvent {
            key: Key::Text(key.into()),
            mods: plain(),
        };
        rt.update(|s, tx| {
            handle_key(s, &ev, tx);
        });
        assert!(rt.state.status_message.is_some(), "{key} says why not");
        assert!(!rt.state.composer_open, "{key}");
        assert!(rt.state.peek_snippet.is_none() && rt.state.def_picker.is_none());
        assert!(nothing_marked(&rt), "{key}");
        assert!(rt.state.diff_opts.expanded_gaps.is_empty(), "{key}");
    }
    rt.update(|s, _| s.settle());
    rest(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(HUNKS));

    // Another version of the file arrived since the last frame was shown: the frame takes
    // the answer and then runs the key. The cursor row the reviewer saw is not the row the
    // key would act on.
    rt.update(|s, _| s.select_file(LONG));
    rt.update(|s, _| s.settle());
    rest(&mut rt);
    text_key(&mut rt, "n");
    assert_eq!(rt.state.cursor_hunk(), Some(1));
    for key in ["x", "X", "c", "E", "K"] {
        rt.update(|s, _| {
            s.toggle_whitespace();
            s.settle();
            s.status_message = None;
        });
        rt.key(KeyEvent {
            key: Key::Text(key.into()),
            mods: plain(),
        });
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| s.settle());
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some("The file in the pane changed. Try again."),
            "{key}"
        );
        assert!(!rt.state.composer_open, "{key}");
        assert!(nothing_marked(&rt), "{key}");
        assert!(rt.state.diff_opts.expanded_gaps.is_empty(), "{key}");
        rest(&mut rt);
    }

    // Once the rows are drawn the key acts.
    text_key(&mut rt, "x");
    rest(&mut rt);
    assert!(!nothing_marked(&rt));
}

#[test]
fn holding_j_in_the_navigator_ends_on_the_last_file_reached() {
    let fx = create_rows_fixture(24);
    let mut state = AppState::from_config(fx.config.clone(), false).load_in_background();
    state.nav_mode = crate::NavViewMode::FlatPath;
    state.settle();
    let paths = state.ordered_visible_paths();
    assert!(paths.len() > 24);
    state.select_file(&paths[0]);
    state.settle();
    let mut rt = window_runtime(state);
    // No poll hook: the answers are applied by hand below, in the order they arrive.
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    assert_eq!(focused_path(&rt.state), Some(paths[0].as_str()));

    // The key repeats faster than any file loads: a file is asked for at every row.
    let held = 20;
    for _ in 0..held {
        rt.key(KeyEvent {
            key: Key::Text("j".into()),
            mods: plain(),
        });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(
        rt.state.selected_path.as_deref(),
        Some(paths[held].as_str())
    );
    assert_eq!(rt.state.outstanding_requests(), held);
    assert_eq!(focused_path(&rt.state), Some(paths[0].as_str()));

    // Every answer but the last is for a file the cursor has left, and is dropped: the pane
    // goes from the file it showed to the file the key was released on, and nowhere between.
    while rt.state.is_loading() {
        assert!(rt.state.apply_next_answer());
        if rt.state.pending_load().is_some() {
            assert_eq!(focused_path(&rt.state), Some(paths[0].as_str()));
        }
    }
    assert_eq!(focused_path(&rt.state), Some(paths[held].as_str()));
    assert!(rt.state.shows_selected_file());
    // The row of the file is in view, though it was far below the rows first shown.
    rest(&mut rt);
    assert!(row_is_visible(
        &rt,
        crate::focus_ui::NAV_SCROLL_KEY,
        &format!("file-row-{}", paths[held])
    ));
}

#[test]
fn the_navigator_cursor_rests_on_headings_and_folders() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING));
    assert_eq!(rt.state.nav_cursor, None);

    // Triage groups: above the first file is the heading of its group.
    text_key(&mut rt, "k");
    let Some(NavHeading::Bucket(source)) = rt.state.nav_cursor.clone() else {
        panic!("the cursor is on {:?}", rt.state.nav_cursor);
    };
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING));
    let heading = format!("bucket-{}", source.label());
    let marked = |rt: &Runtime<AppState>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .is_some_and(|e| e.border_color == Some(focus_colour(rt)))
    };
    assert!(marked(&rt, &heading));

    // `h` closes the group, `l` opens it, `Enter` and `Space` do either.
    text_key(&mut rt, "h");
    assert!(rt.state.collapsed_buckets.contains(&source));
    assert!(rt.find(&format!("file-row-{PRICING}")).is_none());
    text_key(&mut rt, "l");
    assert!(!rt.state.collapsed_buckets.contains(&source));
    press(&mut rt, Key::Enter, plain());
    assert!(rt.state.collapsed_buckets.contains(&source));
    text_key(&mut rt, " ");
    assert!(!rt.state.collapsed_buckets.contains(&source));
    assert!(rt.find(&format!("file-row-{PRICING}")).is_some());
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);

    // Down again: the file, then the heading of the next group, then its file.
    text_key(&mut rt, "j");
    assert_eq!(rt.state.nav_cursor, None);
    assert!(!marked(&rt, &heading));
    text_key(&mut rt, "j");
    assert!(matches!(rt.state.nav_cursor, Some(NavHeading::Bucket(_))));
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING));
    text_key(&mut rt, "j");
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING_TEST));
    assert_eq!(focused_path(&rt.state), Some(PRICING_TEST));

    // The directory tree: `h` on a file goes to its folder, `h` there closes it, `l` opens
    // it and then steps into it.
    rt.update(|s, _| s.nav_mode = crate::NavViewMode::DirectoryTree);
    rest(&mut rt);
    text_key(&mut rt, "h");
    assert_eq!(rt.state.nav_cursor, Some(NavHeading::Dir("tests".into())));
    assert!(marked(&rt, "tree-dir-tests"));
    text_key(&mut rt, "h");
    assert!(rt.state.collapsed_dirs.contains("tests"));
    assert!(rt.find(&format!("tree-file-{PRICING_TEST}")).is_none());
    text_key(&mut rt, "l");
    assert!(!rt.state.collapsed_dirs.contains("tests"));
    text_key(&mut rt, "l");
    assert_eq!(rt.state.nav_cursor, None);
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING_TEST));
    // `Enter` on a file hands the keyboard to the main pane, which shows it.
    press(&mut rt, Key::Enter, plain());
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    assert_eq!(focused_path(&rt.state), Some(PRICING_TEST));
}

#[test]
fn the_source_view_has_the_same_cursor() {
    let fx = create_rows_fixture(0);
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file(LONG, true);
    state.focus = FocusPane::Diff;
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(accessible(&rt, MAIN_PANE_KEY).1, "Source");
    let at = |rt: &Runtime<AppState>| cursor_line(rt).unwrap();
    let shown =
        |rt: &Runtime<AppState>| row_is_visible(rt, "source-scroll", &cursor_element(rt, None));

    assert_eq!(at(&rt), (DiffSide::New, 1));
    assert_cursor_is_marked(&rt, None);
    text_key(&mut rt, "j");
    press(&mut rt, Key::Down, plain());
    assert_eq!(at(&rt), (DiffSide::New, 3));
    assert_cursor_is_marked(&rt, None);
    text_key(&mut rt, "k");
    assert_eq!(at(&rt), (DiffSide::New, 2));

    press(&mut rt, Key::PageDown, plain());
    rest(&mut rt);
    let (_, paged) = at(&rt);
    assert!(paged > 10, "{paged}");
    assert!(shown(&rt));
    assert_cursor_is_marked(&rt, None);
    press(&mut rt, Key::Text("u".into()), ctrl());
    rest(&mut rt);
    assert!(at(&rt).1 < paged);
    assert!(shown(&rt));

    text_key(&mut rt, "G");
    rest(&mut rt);
    assert_eq!(at(&rt), (DiffSide::New, LONG_LINES as u32));
    assert!(shown(&rt));
    assert_cursor_is_marked(&rt, None);
    text_key(&mut rt, "g");
    text_key(&mut rt, "g");
    rest(&mut rt);
    assert_eq!(at(&rt), (DiffSide::New, 1));
    assert_eq!(main_offset(&rt), 0.0);

    // A click and a jump put the cursor where the mark is, and `c` comments on that line.
    click(&mut rt, &crate::source_line_element_key(7));
    rest(&mut rt);
    assert_eq!(at(&rt), (DiffSide::New, 7));
    assert_cursor_is_marked(&rt, None);
    rt.update(|s, tx| s.navigate_to_target(LONG.into(), 640, DiffSide::New, true, Some(tx)));
    rest(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(at(&rt), (DiffSide::New, 640));
    assert_cursor_is_marked(&rt, None);
    assert!(shown(&rt));
    text_key(&mut rt, "c");
    assert!(rt.state.composer_open);
    assert_eq!(rt.state.composer_line, Some(640));
    assert_eq!(rt.state.composer_side, DiffSide::New);
    assert!(drawn_text(&rt).contains(&format!("{LONG}:640")));
    press(&mut rt, Key::Escape, plain());

    // Back in the diff of the same file the cursor is on the first change again: line 640
    // is not a line the diff shows.
    text_key(&mut rt, "o");
    rest(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Diff);
    assert_eq!(at(&rt), (DiffSide::New, 100));
}

#[test]
fn c_comments_on_the_cursor_line_and_brings_it_into_view() {
    let fx = create_rows_fixture(0);
    let mut rt = diff_pane_runtime(&fx, LONG, DiffLayoutMode::Unified);
    text_key(&mut rt, "F");
    rest(&mut rt);

    // The cursor is on the deleted line 450, and the reader has scrolled far away from it.
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::Old, 450, None)));
    scroll_main_to(&mut rt, 0.0);
    let line = crate::diff_line_element_key(DiffLayoutMode::Unified, DiffSide::Old, 450);
    assert!(!row_is_visible(&rt, "diff-scroll", &line));

    // `c` opens the composer on that line, on its side, names it, and shows it.
    text_key(&mut rt, "c");
    rest(&mut rt);
    assert!(rt.state.composer_open);
    assert!(field_has_focus(&rt, crate::COMPOSER_INPUT_KEY));
    assert_eq!(rt.state.composer_line, Some(450));
    assert_eq!(rt.state.composer_side, DiffSide::Old);
    assert!(
        drawn_text(&rt).contains(&format!("{LONG}:450 (old side)")),
        "{}",
        drawn_text(&rt)
    );
    assert!(row_is_visible(&rt, "diff-scroll", &line));
    assert_cursor_is_marked(&rt, Some(DiffLayoutMode::Unified));

    // The comment is stored on the old side of that line and shown under it.
    press(&mut rt, Key::Text("why was this removed?".into()), plain());
    press(&mut rt, Key::Enter, plain());
    rest(&mut rt);
    assert!(!rt.state.composer_open);
    let stored: Vec<(DiffSide, Option<u32>, AnchorKind)> = rt
        .state
        .focused
        .as_ref()
        .unwrap()
        .comments
        .iter()
        .map(|c| (c.side, c.start_line, c.anchor_kind))
        .collect();
    assert_eq!(stored, [(DiffSide::Old, Some(450), AnchorKind::Line)]);
    assert_eq!(cursor_line(&rt), Some((DiffSide::Old, 450)));

    // A rendered preview has no line to see: the comment is on the file. `GUIDE.md` is
    // changed; an unchanged file takes no new comment.
    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file("GUIDE.md", true);
    state.focus = FocusPane::Diff;
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    if !rt.state.preview.active {
        text_key(&mut rt, "M");
        rest(&mut rt);
    }
    assert!(rt.state.markdown_preview_showing());
    text_key(&mut rt, "c");
    assert!(rt.state.composer_open);
    assert_eq!(rt.state.composer_line, None);
    assert_eq!(rt.state.composer_hunk_hash, None);
}

#[test]
fn n_p_and_the_keys_that_move_are_text_in_a_field() {
    let fx = create_symbols_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::AstSymbols;
    state.select_file("src/shapes.rs");
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    let cursor = cursor_line(&rt);
    let selected = rt.state.selected_path.clone();
    let untouched = |rt: &Runtime<AppState>| {
        assert_eq!(cursor_line(rt), cursor);
        assert_eq!(rt.state.selected_path, selected);
    };

    // The filter field of the AST Symbols tab.
    rt.update(|_, tx| tx.focus(crate::symbols_ui::SYMBOL_FILTER_INPUT_KEY, false));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.symbol_filter.focused);
    for key in ["n", "p", "j", "k", "h", "l", "x", "G", "g", "g"] {
        text_key(&mut rt, key);
    }
    assert_eq!(rt.state.symbol_filter.text, "npjkhlxGgg");
    untouched(&rt);
    assert!(!rt.state.pending_g);
    rt.update(|s, tx| {
        s.set_symbol_filter("");
        tx.blur();
    });
    rt.frame(1.0 / 60.0);

    // The comment composer.
    text_key(&mut rt, "c");
    assert!(rt.state.composer_open);
    for key in ["n", "p", "j", "k", "x"] {
        text_key(&mut rt, key);
    }
    assert_eq!(rt.state.composer_body.text, "npjkx");
    untouched(&rt);
    // `Tab` in the dialog is the dialog's: the focus stays where it is.
    let pane = rt.state.focused_pane();
    press(&mut rt, Key::Tab, plain());
    assert!(rt.state.composer_open);
    assert_eq!(rt.state.focused_pane(), pane);
    press(&mut rt, Key::Escape, plain());
    assert!(!rt.state.composer_open);

    // The command palette.
    press(&mut rt, Key::Command('k'), command());
    assert!(rt.state.palette_open);
    for key in ["n", "p", "j"] {
        text_key(&mut rt, key);
    }
    assert_eq!(rt.state.palette_query.text, "npj");
    press(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.focused_pane(), pane);
    untouched(&rt);
    press(&mut rt, Key::Escape, plain());
    assert!(!rt.state.palette_open);

    // With the dialogs closed the keys are the window's again.
    press(&mut rt, Key::Tab, plain());
    assert_ne!(rt.state.focused_pane(), pane);
}

#[test]
fn the_side_panel_takes_the_keys_of_its_tab() {
    let fx = create_symbols_fixture();
    let mut rt = symbols_runtime(&fx, "src/shapes.rs", true);
    rt.on_key = Some(handle_key);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    let cursor = cursor_line(&rt);

    // The side panel has the keyboard and Rune has focused nothing in it, as after a dialog
    // closed: the keys still reach the list of the AST Symbols tab.
    rt.update(|s, _| s.focus = FocusPane::Inspector);
    rt.frame(1.0 / 60.0);
    assert_eq!(rune_focus(&rt), None);
    assert_eq!(rt.state.symbols.cursor(), 0);
    text_key(&mut rt, "j");
    press(&mut rt, Key::Down, plain());
    assert_eq!(rt.state.symbols.cursor(), 2);
    text_key(&mut rt, "k");
    assert_eq!(rt.state.symbols.cursor(), 1);
    assert_eq!(
        cursor_line(&rt),
        cursor,
        "the list cursor is not the line cursor"
    );
    text_key(&mut rt, "G");
    assert_eq!(rt.state.symbols.cursor(), rt.state.symbols.rows().len() - 1);
    text_key(&mut rt, "g");
    text_key(&mut rt, "g");
    assert_eq!(rt.state.symbols.cursor(), 0);
    // `Enter` jumps to the symbol under the list cursor.
    text_key(&mut rt, "j");
    let target = rt.state.symbols.selected().and_then(|item| item.target());
    press(&mut rt, Key::Enter, plain());
    rest(&mut rt);
    assert_eq!(cursor_line(&rt), target);
    assert!(target.is_some());

    // With the list itself focused its own keys are the same ones.
    press(&mut rt, Key::Tab, plain());
    press(&mut rt, Key::Tab, plain());
    press(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.focused_pane(), FocusPane::Inspector);
    assert_eq!(
        rune_focus(&rt).as_deref(),
        Some(crate::symbols_ui::SYMBOL_LIST_KEY)
    );
    let before = rt.state.symbols.cursor();
    text_key(&mut rt, "j");
    assert_eq!(rt.state.symbols.cursor(), before + 1);
    // `/` there is the filter field, and `h` hands the keyboard back to the main pane.
    text_key(&mut rt, "/");
    assert!(rt.state.symbol_filter.focused);
    assert!(!rt.state.palette_open);
    press(&mut rt, Key::Escape, plain());
    text_key(&mut rt, "h");
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
}

#[test]
fn focus_and_keys_on_a_review_without_changes() {
    let fx = create_fixture();
    let out = Command::new("git")
        .args(["checkout", "main"])
        .current_dir(&fx.config.repo_path)
        .output()
        .expect("git");
    assert!(out.status.success());
    let mut state = AppState::from_config(fx.config.clone(), false);
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    assert!(state.entries.is_empty());
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::Comments;
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    assert!(rt.find(MAIN_PANE_EMPTY_KEY).is_some());
    assert_eq!(accessible(&rt, MAIN_PANE_EMPTY_KEY).1, "Diff");

    // The focus goes round the three panes, and every key that moves or acts on a row does
    // nothing where there is no row.
    for (pane, key) in [
        (FocusPane::Files, NAV_PANE_KEY),
        (FocusPane::Diff, MAIN_PANE_EMPTY_KEY),
        (FocusPane::Inspector, SIDE_PANEL_KEY),
    ] {
        assert_eq!(rt.state.focused_pane(), pane);
        assert_eq!(ringed_panes(&rt), [key]);
        for text in [
            "j", "k", "h", "l", "G", "g", "g", "n", "p", "x", "X", "E", "K", " ",
        ] {
            let before = rt.state.focused_pane();
            text_key(&mut rt, text);
            if !matches!(text, "h" | "l") {
                assert_eq!(rt.state.focused_pane(), before, "{text} in {pane:?}");
            }
            rt.update(|s, tx| s.focus_pane(pane, tx));
            rt.frame(1.0 / 60.0);
        }
        for key in [Key::Enter, Key::PageDown, Key::PageUp, Key::Home, Key::End] {
            press(&mut rt, key, plain());
        }
        press(&mut rt, Key::Text("d".into()), ctrl());
        assert_eq!(rt.state.selected_path, None);
        assert_eq!(cursor_line(&rt), None);
        assert!(!rt.state.composer_open && rt.state.peek_snippet.is_none());
        assert_eq!(rt.state.focused_pane(), pane);
        press(&mut rt, Key::Tab, plain());
    }
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);

    // `c` is a comment on the branch, as it was.
    text_key(&mut rt, "c");
    assert!(rt.state.composer_open);
    assert_eq!(rt.state.composer_line, None);
    assert!(drawn_text(&rt).contains("branch"));
}

#[test]
fn the_focus_ring_is_drawn_over_the_whole_pane_above_what_it_holds() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = true;
    let mut rt = runtime(state, true);
    for (pane, key) in [
        (FocusPane::Files, NAV_PANE_KEY),
        (FocusPane::Diff, MAIN_PANE_KEY),
        (FocusPane::Inspector, SIDE_PANEL_KEY),
    ] {
        rt.update(|s, _| s.focus = pane);
        rest(&mut rt);
        assert_eq!(ringed_panes(&rt), [key]);
        let elements = rt.elements();
        let pane_at = elements
            .iter()
            .position(|e| !e.exiting && e.key.as_deref() == Some(key))
            .unwrap();
        let ring_at = elements
            .iter()
            .position(|e| !e.exiting && e.key.as_deref() == Some(crate::focus_ui::PANE_RING_KEY))
            .unwrap();
        let ring = &elements[ring_at];
        assert_eq!(ring.rect, elements[pane_at].rect, "{key}");
        // Drawn after everything else in the pane: the header and the rows with fills of
        // their own (the file header, a hunk card) lie under it, not over it.
        assert!(
            elements
                .iter()
                .enumerate()
                .filter(|(_, e)| !e.exiting && e.parent == Some(pane_at))
                .all(|(i, _)| i <= ring_at),
            "{key}"
        );
    }
}

#[test]
fn the_cursor_scenes_show_the_focus_ring_and_the_cursor_row() {
    let fx = create_fixture();
    for (scene, layout, pane_name) in [
        ("cursor", Some(DiffLayoutMode::SideBySide), "Diff"),
        ("cursor-unified", Some(DiffLayoutMode::Unified), "Diff"),
        ("cursor-source", None, "Source"),
    ] {
        let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
        let (_, apply) = SCENES
            .iter()
            .find(|(name, _)| *name == scene)
            .unwrap_or_else(|| panic!("no scene {scene}"));
        rt.update(|s, _| apply(s));
        rest(&mut rt);
        assert_eq!(ringed_panes(&rt), [MAIN_PANE_KEY], "{scene}");
        assert_eq!(accessible(&rt, MAIN_PANE_KEY).1, pane_name, "{scene}");
        assert_cursor_is_marked(&rt, layout);
        // The mark is at full strength: the pane that has the keyboard is the cursor's.
        let ring = focus_colour(&rt);
        let key = cursor_element(&rt, layout);
        let line = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key.as_str()))
            .unwrap();
        assert_eq!(line.border_color, Some(ring), "{scene}");
    }

    // Every built-in theme draws both in its own focus colour, in both layouts.
    for layout in [DiffLayoutMode::SideBySide, DiffLayoutMode::Unified] {
        let mut state = AppState::from_config(fx.config.clone(), false);
        state.diff_layout = layout;
        state.focus = FocusPane::Diff;
        let mut rt = runtime(state, true);
        let mut colours = std::collections::HashSet::new();
        for id in glintdiff_core::theme::BUILTIN_THEME_IDS {
            rt.update(|s, _| s.set_theme(*id, true));
            rest(&mut rt);
            assert_eq!(rt.state.resolved_theme(true).id, *id);
            assert_eq!(ringed_panes(&rt), [MAIN_PANE_KEY], "{id}");
            assert_cursor_is_marked(&rt, Some(layout));
            colours.insert(format!("{:?}", focus_colour(&rt)));
        }
        assert!(
            colours.len() > 1,
            "the themes have focus colours of their own"
        );
    }

    // In every other scene the cursor row is drawn dimmed while another pane has the keyboard.
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    rest(&mut rt);
    assert_eq!(ringed_panes(&rt), [NAV_PANE_KEY]);
    let key = cursor_element(&rt, Some(DiffLayoutMode::SideBySide));
    let line = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key.as_str()))
        .unwrap();
    assert_eq!(line.border_color, Some(focus_colour(&rt).alpha(0.5)));
}

#[test]
fn focus_and_keys_before_the_change_list_has_arrived() {
    let fx = create_fixture();
    let mut rt = window_runtime(starting_state(&fx));
    // No answer is taken yet: the window stays as its first frame has it.
    rt.poll = None;
    rest(&mut rt);
    assert!(rt.state.is_listing_changes());
    assert!(rt.state.entries.is_empty());
    assert_eq!(accessible(&rt, NAV_PANE_KEY).1, "File navigator");
    assert_eq!(accessible(&rt, MAIN_PANE_EMPTY_KEY).1, "Diff");

    // The focus goes round the panes that show, and a key that moves or acts on a row does
    // nothing where there is no row yet.
    for (pane, key) in [
        (FocusPane::Files, NAV_PANE_KEY),
        (FocusPane::Diff, MAIN_PANE_EMPTY_KEY),
    ] {
        assert_eq!(rt.state.focused_pane(), pane);
        assert_eq!(ringed_panes(&rt), [key]);
        for text in ["j", "k", "G", "g", "g", "n", "p", "x", "X", "E", "K", " "] {
            text_key(&mut rt, text);
            assert_eq!(rt.state.focused_pane(), pane, "{text} in {pane:?}");
        }
        for key in [Key::Enter, Key::PageDown, Key::PageUp, Key::Home, Key::End] {
            press(&mut rt, key, plain());
        }
        press(&mut rt, Key::Text("d".into()), ctrl());
        assert_eq!(rt.state.selected_path, None);
        assert_eq!(rt.state.nav_cursor, None);
        assert_eq!(cursor_line(&rt), None);
        assert!(rt.state.peek_snippet.is_none());
        assert!(rt.state.is_listing_changes(), "no key asked for anything");
        assert_eq!(rt.state.outstanding_requests(), 1);
        press(&mut rt, Key::Tab, plain());
    }
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);

    // The list and its first file arrive while the main pane has the keyboard: it keeps it,
    // on the pane that shows the file now, and the keys have rows to act on.
    press(&mut rt, Key::Tab, plain());
    assert_eq!(rune_focus(&rt).as_deref(), Some(MAIN_PANE_EMPTY_KEY));
    rt.poll = Some(crate::poll_state);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while rt.state.outstanding_requests() > 0 {
        assert!(std::time::Instant::now() < deadline, "the worker answers");
        rt.frame(1.0 / 60.0);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    rest(&mut rt);
    assert_eq!(rune_focus(&rt).as_deref(), Some(MAIN_PANE_KEY));
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING));
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    assert_eq!(ringed_panes(&rt), [MAIN_PANE_KEY]);
    assert_cursor_is_marked(&rt, Some(rt.state.diff_layout));
    let at = cursor_line(&rt);
    text_key(&mut rt, "j");
    assert_ne!(cursor_line(&rt), at);
    assert_cursor_is_marked(&rt, Some(rt.state.diff_layout));
}

#[test]
fn the_navigator_cursor_keeps_its_row_when_the_order_by_size_of_change_settles() {
    let cursor = |s: &AppState| {
        let rows = s.nav_rows();
        let row = s.nav_cursor_row(&rows)?;
        Some((row, rows.file_path(row, &s.entries).map(str::to_string)))
    };

    // The order by size of change is path order until every count is in. The cursor is on
    // the last file of that order.
    let fx = create_fixture();
    let mut state = starting_state(&fx);
    state.nav_mode = crate::NavViewMode::FlatChurn;
    assert!(state.apply_next_answer(), "the change list");
    assert!(state.apply_next_answer(), "the first file");
    assert!(state.summary.pending_stats > 0);
    let mut rt = window_runtime(state);
    rt.poll = None;
    rest(&mut rt);
    text_key(&mut rt, "G");
    let (row, path) = cursor(&rt.state).expect("a cursor");
    let path = path.expect("a file");
    assert_eq!(row, rt.state.entries.len() - 1);
    assert_eq!(rt.state.selected_path.as_deref(), Some(path.as_str()));

    // The counts arrive and the rows are sorted once: the cursor is on the same file, at
    // the place the file has now, and the next step goes from there.
    rt.update(|s, _| s.settle());
    rest(&mut rt);
    assert_eq!(rt.state.summary.pending_stats, 0);
    let order = rt.state.ordered_visible_paths();
    let now = order.iter().position(|p| *p == path).unwrap();
    assert_ne!(
        now, row,
        "the fixture's last file by path is not its smallest change"
    );
    assert_eq!(cursor(&rt.state), Some((now, Some(path.clone()))));
    assert_eq!(rt.state.selected_path.as_deref(), Some(path.as_str()));
    assert_eq!(focused_path(&rt.state), Some(path.as_str()));
    text_key(&mut rt, "j");
    rt.update(|s, _| s.settle());
    assert_eq!(rt.state.selected_path.as_ref(), order.get(now + 1));

    // A heading has no counts: the cursor that rests on one stays there.
    let mut state = starting_state(&fx);
    assert!(state.apply_next_answer(), "the change list");
    assert!(state.apply_next_answer(), "the first file");
    let mut rt = window_runtime(state);
    rt.poll = None;
    rest(&mut rt);
    text_key(&mut rt, "k");
    let heading = rt.state.nav_cursor.clone();
    assert!(
        matches!(heading, Some(NavHeading::Bucket(_))),
        "{heading:?}"
    );
    let at = cursor(&rt.state);
    rt.update(|s, _| s.settle());
    rest(&mut rt);
    assert_eq!(rt.state.summary.pending_stats, 0);
    assert_eq!(rt.state.nav_cursor, heading);
    assert_eq!(cursor(&rt.state), at);
}

/// Presses and releases on the first text the frame draws that contains `shown`.
fn click_text(rt: &mut Runtime<AppState>, shown: &str) {
    let [x, y, _, h] = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains(shown)))
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("no text {shown:?}"));
    rt.pointer_down(x + 2.0, y + h / 2.0);
    rt.pointer_up(x + 2.0, y + h / 2.0);
}

/// Text that can be selected takes a press for itself, to start a selection: the pane it is
/// in has the keyboard all the same.
#[test]
fn a_click_on_text_that_can_be_selected_gives_its_pane_the_keyboard() {
    // A rendered Markdown document in the main pane.
    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file("GUIDE.md");
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    text_key(&mut rt, "F");
    rest(&mut rt);
    if !rt.state.preview.active {
        text_key(&mut rt, "M");
        rest(&mut rt);
    }
    assert!(
        rt.state.markdown_preview_showing(),
        "{:?}",
        rt.state.status_message
    );
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    click_text(&mut rt, "Intro with");
    rest(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    assert_eq!(ringed_panes(&rt), [MAIN_PANE_KEY]);
    // The keys that move are the main pane's now: the file stays.
    text_key(&mut rt, "j");
    assert_eq!(rt.state.selected_path.as_deref(), Some("GUIDE.md"));

    // The description of a pull request in the side panel.
    let fx = create_issue_fixture();
    let mut rt = pr_tab_with_description(&fx, "Body of the description.\n");
    rt.on_key = Some(handle_key);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    let selected = rt.state.selected_path.clone();
    assert!(selected.is_some());
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    click_text(&mut rt, "Body of the description.");
    rest(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Inspector);
    assert_eq!(ringed_panes(&rt), [SIDE_PANEL_KEY]);
    text_key(&mut rt, "j");
    assert_eq!(rt.state.selected_path, selected);

    // A press outside every pane, on the title bar, moves nothing.
    let [x, y, _, h] = rect_of_key(&rt, "top-toolbar");
    rt.pointer_down(x + 2.0, y + h / 2.0);
    rt.pointer_up(x + 2.0, y + h / 2.0);
    rest(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Inspector);
}

/// The navigator's cursor was on a heading when a file was opened some other way: the next
/// key starts from that file, not from the heading.
#[test]
fn the_navigator_cursor_follows_a_file_that_was_opened_another_way() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING));
    text_key(&mut rt, "k");
    assert!(matches!(rt.state.nav_cursor, Some(NavHeading::Bucket(_))));

    // A click on another file: the cursor is on it.
    click(&mut rt, &format!("file-row-{PRICING_TEST}"));
    rest(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING_TEST));
    assert_eq!(rt.state.nav_cursor, None);
    text_key(&mut rt, "k");
    assert!(matches!(rt.state.nav_cursor, Some(NavHeading::Bucket(_))));
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING_TEST));

    // The same file loaded again is no reason to move the cursor off the heading.
    let heading = rt.state.nav_cursor.clone();
    rt.update(|s, _| s.select_file(PRICING_TEST));
    rest(&mut rt);
    assert_eq!(rt.state.nav_cursor, heading);

    // A jump from elsewhere (the palette, a comment, a definition) selects through the same
    // call as the click.
    rt.update(|s, _| s.select_file(PRICING));
    rest(&mut rt);
    assert_eq!(rt.state.nav_cursor, None);
    text_key(&mut rt, "j");
    assert!(matches!(rt.state.nav_cursor, Some(NavHeading::Bucket(_))));
    text_key(&mut rt, "j");
    assert_eq!(rt.state.selected_path.as_deref(), Some(PRICING_TEST));
}

/// A key that marks a hunk marks one the reviewer can see: not behind a rendered preview,
/// and not on a cursor line the pane was scrolled away from.
#[test]
fn hunk_keys_wait_for_a_cursor_line_that_is_in_view() {
    use glintdiff_core::store::DerivedStatus;

    let fx = create_rows_fixture(0);
    let mut rt = diff_pane_runtime(&fx, LONG, DiffLayoutMode::Unified);
    let statuses =
        |rt: &Runtime<AppState>| rt.state.focused.as_ref().unwrap().hunk_statuses.clone();
    let unreviewed = statuses(&rt);
    assert!(unreviewed.iter().all(|s| *s == DerivedStatus::Unreviewed));
    text_key(&mut rt, "G");
    let cursor = cursor_line(&rt).unwrap();
    let line = crate::diff_line_element_key(DiffLayoutMode::Unified, cursor.0, cursor.1);
    assert!(row_is_visible(&rt, "diff-scroll", &line));

    // The wheel takes the pane back to the top; the cursor line is far below.
    let (x, y) = rt.find(crate::preview::DIFF_SCROLL_KEY).expect("diff pane");
    let wheel_to_top = |rt: &mut Runtime<AppState>| {
        for _ in 0..200 {
            if main_offset(rt) <= 0.0 {
                break;
            }
            rt.wheel(x, y, 400.0);
            rt.frame(1.0 / 60.0);
        }
        rest(rt);
        assert_eq!(main_offset(rt), 0.0);
    };
    wheel_to_top(&mut rt);
    assert!(!row_is_visible(&rt, "diff-scroll", &line));
    for key in ["x", "X", "E"] {
        wheel_to_top(&mut rt);
        rt.update(|s, _| s.status_message = None);
        let hidden = rt.state.focused.as_ref().unwrap().diff.hunks[4].hidden_before;
        let mods = if key == "x" { plain() } else { shift() };
        press(&mut rt, Key::Text(key.into()), mods);
        rest(&mut rt);
        assert_eq!(statuses(&rt), unreviewed, "{key}");
        assert_eq!(
            rt.state.focused.as_ref().unwrap().diff.hunks[4].hidden_before,
            hidden,
            "{key}"
        );
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some("The cursor line was out of view. Press the key again."),
            "{key}"
        );
        // The key showed the line, and the cursor is where it was.
        assert!(row_is_visible(&rt, "diff-scroll", &line), "{key}");
        assert_eq!(cursor_line(&rt), Some(cursor), "{key}");
    }

    // Pressed again, with the line in view, it acts.
    text_key(&mut rt, "x");
    rest(&mut rt);
    assert_eq!(statuses(&rt)[4], DerivedStatus::Reviewed);

    // Behind a rendered preview there is no hunk to see.
    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file("GUIDE.md");
    state.focus = FocusPane::Diff;
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    text_key(&mut rt, "F");
    rest(&mut rt);
    if !rt.state.preview.active {
        text_key(&mut rt, "M");
        rest(&mut rt);
    }
    assert!(
        rt.state.markdown_preview_showing(),
        "{:?}",
        rt.state.status_message
    );
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Diff);
    let before = statuses(&rt);
    for key in ["x", "X", "E"] {
        rt.update(|s, _| s.status_message = None);
        let mods = if key == "x" { plain() } else { shift() };
        press(&mut rt, Key::Text(key.into()), mods);
        rest(&mut rt);
        assert_eq!(statuses(&rt), before, "{key}");
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some("Hunks are marked in the Diff view."),
            "{key}"
        );
    }
}

/// `e` opens the file on disk, which has no deleted lines: from one, the editor gets the
/// line that follows it there.
#[test]
fn the_editor_opens_at_a_line_of_the_file_on_disk() {
    let fx = create_rows_fixture(0);
    let mut rt = diff_pane_runtime(&fx, LONG, DiffLayoutMode::Unified);

    // Line 450 is rewritten: the deleted line is followed by the line that replaced it.
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::Old, 450, None)));
    rest(&mut rt);
    assert_eq!(rt.state.cursor_line_on_disk(), Some(450));
    // A line of the new side is itself.
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, 452, None)));
    assert_eq!(rt.state.cursor_line_on_disk(), Some(452));
    // Split layout: the row of a deleted line shows what replaced it beside it.
    rt.update(|s, _| {
        s.diff_layout = DiffLayoutMode::SideBySide;
        s.active_diff_cursor = Some((DiffSide::Old, 450, None));
    });
    rest(&mut rt);
    assert_eq!(rt.state.cursor_line_on_disk(), Some(450));
    // The Source view shows the file as it is.
    text_key(&mut rt, "o");
    rest(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    let line = cursor_line(&rt).unwrap().1;
    assert_eq!(rt.state.cursor_line_on_disk(), Some(line));
}

/// `gd` and `K` in the Source view of a file the review does not change looked the cursor
/// line up in the diff of another file.
#[test]
fn go_to_definition_is_refused_in_a_file_the_review_does_not_change() {
    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file(PRICING);
    state.open_repo_file("NOTES.md", true);
    state.focus = FocusPane::Diff;
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    rest(&mut rt);
    if rt.state.preview.active {
        text_key(&mut rt, "M");
        rest(&mut rt);
    }
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    assert_eq!(rt.state.shown_path(), Some("NOTES.md"));
    assert_eq!(focused_path(&rt.state), Some(PRICING));

    for peek in [false, true] {
        rt.update(|s, _| s.status_message = None);
        if peek {
            press(&mut rt, Key::Text("K".into()), shift());
        } else {
            text_key(&mut rt, "g");
            text_key(&mut rt, "d");
        }
        rest(&mut rt);
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some("Go to definition starts from a file this review changes."),
            "peek: {peek}"
        );
        assert!(rt.state.peek_snippet.is_none(), "peek: {peek}");
        assert_eq!(rt.state.shown_path(), Some("NOTES.md"), "peek: {peek}");
    }
}

/// A comment on a hunk is drawn between the hunk's header and its first line: `n` and `p`
/// still land on that line, and `x` there marks the hunk the comment is on.
#[test]
fn n_and_p_land_on_the_first_line_of_a_hunk_that_has_a_comment() {
    use glintdiff_core::store::DerivedStatus;

    let fx = create_rows_fixture(0);
    for layout in [DiffLayoutMode::SideBySide, DiffLayoutMode::Unified] {
        let mut state = AppState::from_config(fx.config.clone(), false);
        state.diff_layout = layout;
        state.select_file(LONG);
        let hunks: Vec<(String, u32)> = {
            let hunks = &state.focused.as_ref().unwrap().diff.hunks;
            hunks
                .iter()
                .map(|h| (h.hunk_hash.clone(), h.new_start))
                .collect()
        };
        assert_eq!(hunks.len(), 5);
        let ws = state.workspace.as_ref().unwrap();
        for hunk in [1, 2] {
            ws.store
                .add_comment(&NewComment {
                    session_id: ws.session.id,
                    path: Some(LONG.into()),
                    anchor_kind: AnchorKind::Hunk,
                    side: DiffSide::New,
                    start_line: None,
                    end_line: None,
                    hunk_hash: Some(hunks[hunk].0.clone()),
                    label: "question".into(),
                    blocking: false,
                    body: format!("on hunk {hunk}"),
                    snippet: None,
                })
                .unwrap();
        }
        state.refresh_entries();
        state.select_file(LONG);
        state.focus = FocusPane::Diff;
        let mut rt = window_runtime(state);
        rt.poll = Some(crate::poll_state);
        rest(&mut rt);
        // The comments are rows of the pane, each directly under a header.
        let rows = rt.state.diff_rows();
        for hunk in [1, 2] {
            let header = rows.hunk_header_row(hunk).unwrap();
            assert!(matches!(
                rows.get(header + 1),
                Some(crate::rows::DiffRow::LineComment { .. })
            ));
        }

        // Without comments `n` lands on the first line of each hunk; with them it does too.
        let first_lines: Vec<u32> = (0..5)
            .map(|hunk| {
                let row = rows.first_line_of_hunk(hunk).unwrap();
                let focused = rt.state.focused.as_ref().unwrap();
                rows.line_at(row, focused).unwrap().1
            })
            .collect();
        assert_eq!(rt.state.cursor_hunk(), Some(0), "{layout:?}");
        for (hunk, &line) in first_lines.iter().enumerate().skip(1) {
            text_key(&mut rt, "n");
            assert_eq!(cursor_line(&rt).map(|c| c.1), Some(line), "{layout:?}");
            assert_eq!(rt.state.cursor_hunk(), Some(hunk), "{layout:?}");
            assert_cursor_is_marked(&rt, Some(layout));
        }
        for (hunk, &line) in first_lines.iter().enumerate().take(4).skip(1).rev() {
            text_key(&mut rt, "p");
            assert_eq!(cursor_line(&rt).map(|c| c.1), Some(line), "{layout:?}");
            assert_eq!(rt.state.cursor_hunk(), Some(hunk), "{layout:?}");
        }

        // `k` from the first line of a hunk with a comment goes over the comment and the
        // header to the hunk above; `j` comes back the same way.
        let at = cursor_line(&rt);
        text_key(&mut rt, "k");
        assert_eq!(rt.state.cursor_hunk(), Some(0), "{layout:?}");
        text_key(&mut rt, "j");
        assert_eq!(cursor_line(&rt), at, "{layout:?}");

        // `x` on that line marks the hunk the comment is on.
        text_key(&mut rt, "x");
        rest(&mut rt);
        let statuses = rt.state.focused.as_ref().unwrap().hunk_statuses.clone();
        let mut expected = vec![DerivedStatus::Unreviewed; 5];
        expected[1] = DerivedStatus::Reviewed;
        assert_eq!(statuses, expected, "{layout:?}");
        text_key(&mut rt, "x");
        rest(&mut rt);
    }
}

/// A start can put a notice in the status bar of its first frame. Giving another pane the
/// keyboard and moving a cursor say nothing there, so the notice stays until a key that acts
/// has something to say.
#[cfg(unix)]
#[test]
fn a_change_of_focus_and_a_cursor_move_leave_the_startup_notice_in_the_status_bar() {
    use glintdiff_core::config_paths::{ConfigPaths, PathEnv, Platform};

    const NOTICE: &str = "Settings now live in ~/.config/glintdiff/config.toml; they are read \
                          from ~/Library/Application Support/glintdiff/config.toml until you \
                          save in Settings (the old file is kept).";

    let home = tempfile::tempdir().unwrap();
    let old_dir = home.path().join("Library/Application Support/glintdiff");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::write(old_dir.join("config.toml"), "[diff]\ncontext_lines = 7\n").unwrap();
    let paths = ConfigPaths::from_env(&PathEnv {
        platform: Platform::MacOs,
        home: Some(home.path().to_path_buf()),
        ..PathEnv::default()
    });
    let fx = create_fixture();
    let state = AppState::from_config_in_background_at(fx.config.clone(), &paths, false)
        .with_moved_settings_notice();
    assert!(state.startup_error.is_none(), "{:?}", state.startup_error);
    let shows_notice = |rt: &Runtime<AppState>| frame_texts(rt).iter().any(|t| t == NOTICE);
    let mut rt = window_runtime(state);

    // Before the change list is there: the focus goes round, and the keys that move find
    // nothing to move on.
    rt.poll = None;
    rest(&mut rt);
    assert!(rt.state.is_listing_changes());
    assert!(shows_notice(&rt));
    for _ in 0..2 {
        press(&mut rt, Key::Tab, plain());
        for text in ["j", "k", "G", "n", "p"] {
            text_key(&mut rt, text);
        }
        assert!(shows_notice(&rt), "{:?}", rt.state.status_message);
    }
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);

    // The list and the first file arrive through the window's poll.
    rt.poll = Some(crate::poll_state);
    for _ in 0..600 {
        rest(&mut rt);
        if rt.state.outstanding_requests() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(rt.state.outstanding_requests(), 0);
    assert_eq!(focused_path(&rt.state), Some(PRICING));
    assert!(shows_notice(&rt), "{:?}", rt.state.status_message);

    // The navigator's cursor on a heading, the keyboard in the main pane, and the cursor
    // line moved by keys and by a click.
    text_key(&mut rt, "k");
    assert!(rt.state.nav_cursor.is_some());
    assert!(shows_notice(&rt), "{:?}", rt.state.status_message);
    press(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    let before = cursor_line(&rt);
    for text in ["j", "j", "k", "G", "n", "p"] {
        text_key(&mut rt, text);
        assert!(shows_notice(&rt), "{text}: {:?}", rt.state.status_message);
    }
    press(&mut rt, Key::PageUp, plain());
    press(&mut rt, Key::Home, plain());
    let line = crate::diff_line_element_key(rt.state.diff_layout, DiffSide::New, 3);
    click(&mut rt, &line);
    rest(&mut rt);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 3)));
    assert_ne!(cursor_line(&rt), before);
    assert!(shows_notice(&rt), "{:?}", rt.state.status_message);
    press(&mut rt, Key::Tab, shift());
    assert_eq!(rt.state.focused_pane(), FocusPane::Files);
    assert!(shows_notice(&rt), "{:?}", rt.state.status_message);
    assert_eq!(rt.state.status_message.as_deref(), Some(NOTICE));
}

// ----- Selecting and copying text --------------------------------------------------------

/// A press at `from`, moved to `to` in steps as a hand drags, and released there.
fn drag_select(rt: &mut Runtime<AppState>, (x0, y0): (f32, f32), (x1, y1): (f32, f32)) {
    rt.pointer_move(x0, y0);
    rt.pointer_down(x0, y0);
    rt.frame(1.0 / 60.0);
    for step in 1..=6 {
        let f = step as f32 / 6.0;
        rt.pointer_move(x0 + (x1 - x0) * f, y0 + (y1 - y0) * f);
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_up(x1, y1);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
}

/// `count` presses at one point, close enough in time to be a double or triple click.
fn click_times(rt: &mut Runtime<AppState>, (x, y): (f32, f32), count: usize) {
    rt.pointer_move(x, y);
    for _ in 0..count {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }
    rt.frame(1.0 / 60.0);
}

/// Just inside the start of the text drawn in `rect`: before its first character.
fn text_start(rect: [f32; 4]) -> (f32, f32) {
    (rect[0] + 0.5, rect[1] + rect[3].min(14.0) / 2.0)
}

/// Past the end of the last line of the text drawn in `rect`.
fn text_end(rect: [f32; 4]) -> (f32, f32) {
    (
        rect[0] + rect[2] - 1.0,
        rect[1] + rect[3] - rect[3].min(14.0) / 2.0,
    )
}

/// The rectangle of the code of line `line` on `side` in the diff, as `layout` draws it.
fn code_rect(
    rt: &Runtime<AppState>,
    layout: DiffLayoutMode,
    side: DiffSide,
    line: u32,
) -> [f32; 4] {
    let row = format!("/{}/", crate::diff_line_element_key(layout, side, line));
    rt.elements()
        .into_iter()
        .find(|e| {
            !e.exiting
                && e.path.contains(&row)
                && e.key.as_deref() == Some(crate::copy_ui::code_key(side))
        })
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("no code of line {line} ({side:?}, {layout:?})"))
}

/// The rectangle of the code of line `line` in the Source view.
fn source_code_rect(rt: &Runtime<AppState>, line: u32) -> [f32; 4] {
    let row = format!("/{}/", crate::source_line_element_key(line));
    rt.elements()
        .into_iter()
        .find(|e| {
            !e.exiting
                && e.path.contains(&row)
                && e.key.as_deref() == Some(crate::copy_ui::CODE_NEW_KEY)
        })
        .map(|e| e.rect)
        .unwrap_or_else(|| panic!("no code of line {line} in the Source view"))
}

/// Presses `⌘C` as the window delivers it and returns what it put on the clipboard.
fn copy_text(rt: &mut Runtime<AppState>) -> Option<String> {
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    window_key(rt, Key::Command('c'), cmd());
    clipboard.text().map(|text| text.to_string())
}

fn cmd() -> Mods {
    Mods {
        cmd: true,
        ..Mods::default()
    }
}

const SELECT_MD: &str = "---\ntitle: Select me\n---\n\nFirst paragraph with a [link](NOTES.md).\n\n> [!NOTE]\n> Inside the note.\n\n| Kind | Opens as |\n|------|----------|\n| Image | Preview |\n\n```rust\nfn main() {}\n```\n\nLast paragraph here.\n";

#[test]
fn the_markdown_preview_selects_across_its_blocks_like_a_page() {
    let fx = create_preview_fixture();
    std::fs::write(fx.config.repo_path.join("SELECT.md"), SELECT_MD).unwrap();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_repo_file("SELECT.md", true);
    state.toggle_preview();
    let mut rt = window_runtime(state);
    rt.state.preview.wait_for_images();
    settle_frames(&mut rt);

    // From the front matter, across the callout, the table and the code block, into the last
    // paragraph: one selection, copied as plain text.
    let from = text_start(rect_of_text(&rt, "title"));
    let to = text_end(rect_of_text(&rt, "Last paragraph here."));
    drag_select(&mut rt, from, to);
    // The properties copy as key and value, the table's cells side by side, and none of the
    // markup is copied.
    assert_eq!(
        copy_text(&mut rt).as_deref(),
        Some(
            "title\tSelect me\n\nFirst paragraph with a link.\n\nNote\n\nInside the note.\n\n\
             Kind\tOpens as\nImage\tPreview\n\nfn main() {}\n\nLast paragraph here."
        )
    );

    // A double click takes a word, a triple click its paragraph.
    let paragraph = rect_of_text(&rt, "First paragraph with a link.");
    let on_word = (paragraph[0] + 40.0, paragraph[1] + paragraph[3] / 2.0);
    click_times(&mut rt, on_word, 2);
    assert_eq!(
        rt.selected_text().as_deref().map(str::trim_end),
        Some("paragraph")
    );
    click_times(&mut rt, on_word, 3);
    assert_eq!(
        rt.selected_text().as_deref().map(str::trim_end),
        Some("First paragraph with a link.")
    );

    // `⌘A` after a click in the document selects the document, and nothing outside it.
    rt.frame(1.0);
    click_times(&mut rt, on_word, 1);
    window_key(&mut rt, Key::Command('a'), cmd());
    let all = rt.selected_text().expect("all of the document");
    assert!(
        all.starts_with("title") && all.ends_with("Last paragraph here."),
        "{all:?}"
    );
    assert!(!all.contains("src/pricing.rs"), "{all:?}");

    // A click on a link still opens it.
    rt.frame(1.0);
    let link = rt.find("NOTES.md").expect("the link");
    click_times(&mut rt, link, 1);
    assert_eq!(rt.state.selected_path.as_deref(), Some("NOTES.md"));
}

#[test]
fn a_description_selects_across_its_callouts() {
    let fx = create_issue_fixture();
    let mut rt = pr_tab_with_description(
        &fx,
        "First paragraph here.\n\n> [!NOTE]\n> Inside the note.\n\nSecond paragraph there.\n",
    );
    rt.on_key = Some(handle_key);
    settle_frames(&mut rt);
    let from = text_start(rect_of_text(&rt, "First paragraph here."));
    let to = text_end(rect_of_text(&rt, "Second paragraph there."));
    drag_select(&mut rt, from, to);
    assert_eq!(
        copy_text(&mut rt).as_deref(),
        Some("First paragraph here.\n\nNote\n\nInside the note.\n\nSecond paragraph there.")
    );
}

#[test]
fn a_comment_body_selects_as_one_and_alone() {
    let fx = create_issue_fixture();
    let mut rt = markdown_comments_runtime(&fx);
    rt.on_key = Some(handle_key);
    let card = |rt: &Runtime<AppState>, shown: &str| {
        rt.elements()
            .into_iter()
            .find(|e| {
                !e.exiting
                    && e.path.contains("/diff-rows/")
                    && e.text.as_deref().is_some_and(|t| t.starts_with(shown))
            })
            .map(|e| e.rect)
            .unwrap_or_else(|| panic!("no {shown:?} in the diff"))
    };
    // Across the list and the callout of the comment on the diff, and on into its reply: the
    // selection stays in the body it started in.
    let from = text_start(card(&rt, "Rename"));
    let to = text_end(card(&rt, "Renamed in the next commit"));
    drag_select(&mut rt, from, to);
    assert_eq!(
        copy_text(&mut rt).as_deref(),
        Some(
            "Rename parse to parse_config:\n\n- it reads the file and checks it\n- see the guide\n\n\
             Warning\n\nPlugins still call the old name; see #37."
        )
    );

    // A body shown as the text it is (one that was not prepared) can be selected too.
    rt.update(|s, _| {
        if let Some(focused) = &mut s.focused {
            focused.comments[0].body = "Words as written".to_string();
        }
        s.main_rows_changed();
    });
    settle_frames(&mut rt);
    let plain = card(&rt, "Words as written");
    click_times(&mut rt, (plain[0] + 3.0, plain[1] + 7.0), 2);
    assert_eq!(
        rt.selected_text().as_deref().map(str::trim_end),
        Some("Words")
    );
}

/// A window runtime on the rows fixture with `path` in the pane, laid out as `layout`.
fn selection_runtime(fx: &Fixture, path: &str, layout: DiffLayoutMode) -> Runtime<AppState> {
    let mut rt = rows_runtime(fx, path);
    rt.on_key = Some(handle_key);
    rt.poll = Some(crate::poll_state);
    rt.update(|s, _| s.diff_layout = layout);
    settle_frames(&mut rt);
    // Whatever animates as the pane comes up has finished: rows stay where they are drawn.
    rt.frame(1.0);
    settle_frames(&mut rt);
    rt
}

#[test]
fn a_drag_across_lines_copies_their_code_only_and_moves_nothing() {
    use DiffLayoutMode::{SideBySide, Unified};
    let fx = create_rows_fixture(0);

    // Unified: a context line, the removed and the added version of line 100, and another
    // context line. No line numbers, no signs, no hunk header.
    let mut rt = selection_runtime(&fx, LONG, Unified);
    let offset = rt.state.preview.text_scroll_offset();
    let cursor = cursor_line(&rt);
    let from = text_start(code_rect(&rt, Unified, DiffSide::New, 99));
    let to = text_end(code_rect(&rt, Unified, DiffSide::New, 101));
    drag_select(&mut rt, from, to);
    assert_eq!(
        copy_text(&mut rt).as_deref(),
        Some(
            "    let line_99 = 99;\n    let line_100 = 100;\n    let changed_100 = 100 + 1;\n    let line_101 = 101;"
        )
    );
    assert_eq!(rt.state.status_message.as_deref(), Some("Copied 4 lines"));
    assert_eq!(
        rt.state.preview.text_scroll_offset(),
        offset,
        "the viewport stays"
    );
    assert_eq!(
        cursor_line(&rt),
        cursor,
        "a drag leaves the cursor where it was"
    );

    // A click on a line still puts the cursor on it, and ends the selection.
    let at = text_start(code_rect(&rt, Unified, DiffSide::New, 101));
    click_times(&mut rt, at, 1);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 101)));
    assert_eq!(rt.selected_text(), None);

    // Split: the lines of the side the selection started on, whichever way it runs.
    let mut rt = selection_runtime(&fx, LONG, SideBySide);
    let from = text_start(code_rect(&rt, SideBySide, DiffSide::New, 99));
    let to = text_end(code_rect(&rt, SideBySide, DiffSide::New, 101));
    drag_select(&mut rt, from, to);
    let new_side = "    let line_99 = 99;\n    let changed_100 = 100 + 1;\n    let line_101 = 101;";
    assert_eq!(copy_text(&mut rt).as_deref(), Some(new_side));
    assert_eq!(rt.state.code_selection_side, Some(DiffSide::New));

    // The Copy of a right click on the code copies as `⌘C` does.
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.state.status_message = None;
    let (x, y) = text_start(code_rect(&rt, SideBySide, DiffSide::New, 100));
    rt.secondary_down(x + 4.0, y);
    rt.secondary_up(x + 4.0, y);
    rt.frame(1.0 / 60.0);
    let menu = rt.popup_menu().expect("the code's menu");
    assert!(menu.find("copy").is_some_and(|item| item.is_enabled()));
    rt.resolve_popup(Some("copy")).unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(
        clipboard.text().map(|t| t.to_string()).as_deref(),
        Some(new_side)
    );
    assert_eq!(rt.state.status_message.as_deref(), Some("Copied 3 lines"));

    rt.frame(1.0);
    let from = text_end(code_rect(&rt, SideBySide, DiffSide::Old, 101));
    let to = text_start(code_rect(&rt, SideBySide, DiffSide::Old, 99));
    drag_select(&mut rt, from, to);
    assert_eq!(
        copy_text(&mut rt).as_deref(),
        Some("    let line_99 = 99;\n    let line_100 = 100;\n    let line_101 = 101;")
    );
    assert_eq!(rt.state.code_selection_side, Some(DiffSide::Old));

    // A click elsewhere ends it, and both sides can be selected again.
    let at = text_start(code_rect(&rt, SideBySide, DiffSide::New, 101));
    click_times(&mut rt, at, 1);
    assert_eq!(rt.selected_text(), None);
    assert_eq!(rt.state.code_selection_side, None);
}

#[test]
fn a_copy_keeps_blank_lines_and_the_side_a_drag_started_on_at_its_edge() {
    use DiffLayoutMode::{SideBySide, Unified};
    let fx = create_rows_fixture(0);
    std::fs::write(
        fx.config.repo_path.join("src/gaps.rs"),
        "fn a() {}\n\nfn b() {}\n\n\nfn c() {}\n",
    )
    .unwrap();

    // Blank lines have nothing to select, and are still lines of the copy.
    let mut rt = selection_runtime(&fx, "src/gaps.rs", Unified);
    let from = text_start(code_rect(&rt, Unified, DiffSide::New, 1));
    let to = text_end(code_rect(&rt, Unified, DiffSide::New, 6));
    drag_select(&mut rt, from, to);
    assert_eq!(
        copy_text(&mut rt).as_deref(),
        Some("fn a() {}\n\nfn b() {}\n\n\nfn c() {}")
    );
    assert_eq!(rt.state.status_message.as_deref(), Some("Copied 6 lines"));

    // A drag that starts past the end of a line of the new side, where nothing of that line
    // is selected, still started on the new side; the copy starts at the next line.
    let mut rt = selection_runtime(&fx, LONG, SideBySide);
    let from = text_end(code_rect(&rt, SideBySide, DiffSide::New, 99));
    let to = text_end(code_rect(&rt, SideBySide, DiffSide::New, 101));
    drag_select(&mut rt, from, to);
    assert_eq!(rt.state.code_selection_side, Some(DiffSide::New));
    assert_eq!(
        copy_text(&mut rt).as_deref(),
        Some("    let changed_100 = 100 + 1;\n    let line_101 = 101;")
    );

    // And one that starts at the very start of a line of the old side, upwards.
    rt.frame(1.0);
    let from = text_start(code_rect(&rt, SideBySide, DiffSide::Old, 101));
    let to = text_start(code_rect(&rt, SideBySide, DiffSide::Old, 99));
    drag_select(&mut rt, from, to);
    assert_eq!(rt.state.code_selection_side, Some(DiffSide::Old));
    assert_eq!(
        copy_text(&mut rt).as_deref(),
        Some("    let line_99 = 99;\n    let line_100 = 100;")
    );
}

#[test]
fn a_selection_reaches_past_the_rows_in_view_and_scrolling_keeps_it() {
    use DiffLayoutMode::{SideBySide, Unified};
    let fx = create_rows_fixture(0);
    let mut rt = selection_runtime(&fx, LONG, Unified);
    rt.update(|s, _| {
        s.toggle_full_context();
        s.settle();
    });
    scroll_main_to(&mut rt, 0.0);
    rt.frame(1.0);
    settle_frames(&mut rt);

    // `⌘A` while the file navigator has the keyboard selects nothing of the diff.
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    rt.frame(1.0 / 60.0);
    window_key(&mut rt, Key::Command('a'), cmd());
    assert_eq!(rt.selected_text(), None);

    // After a click in the code it selects the whole diff, also the rows that were never
    // built, and copies its code: every line of it, without anything else of a row.
    let offset = rt.state.preview.text_scroll_offset();
    let at = text_start(code_rect(&rt, Unified, DiffSide::New, 1));
    click_times(&mut rt, at, 1);
    window_key(&mut rt, Key::Command('a'), cmd());
    let whole: Vec<String> = rt
        .state
        .focused
        .as_ref()
        .unwrap()
        .diff
        .hunks
        .iter()
        .flat_map(|hunk| hunk.lines.iter().map(|line| line.content.clone()))
        .collect();
    assert!(whole.len() > LONG_LINES);
    assert_eq!(copy_text(&mut rt), Some(whole.join("\n")));
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(format!("Copied {} lines", whole.len()).as_str())
    );
    assert_eq!(
        rt.state.preview.text_scroll_offset(),
        offset,
        "the viewport stays"
    );

    // A selection scrolled out of view and back is still there.
    rt.frame(1.0);
    let from = text_start(code_rect(&rt, Unified, DiffSide::New, 2));
    let to = text_end(code_rect(&rt, Unified, DiffSide::New, 3));
    drag_select(&mut rt, from, to);
    let selected = rt.selected_text();
    assert_eq!(
        selected.as_deref(),
        Some("    let line_2 = 2;\n    let line_3 = 3;")
    );
    scroll_main_to(&mut rt, 9_000.0);
    assert_eq!(rt.selected_text(), selected);
    assert_eq!(
        copy_text(&mut rt),
        selected,
        "copied while its rows are out of view"
    );
    scroll_main_to(&mut rt, 0.0);
    assert_eq!(rt.selected_text(), selected);

    // Split: `⌘A` takes the side of the line clicked.
    rt.update(|s, _| s.diff_layout = SideBySide);
    settle_frames(&mut rt);
    let at = text_start(code_rect(&rt, SideBySide, DiffSide::New, 1));
    click_times(&mut rt, at, 1);
    rt.physical_input(rune::PhysicalInput::Modifiers(cmd()));
    window_key(&mut rt, Key::Command('a'), cmd());
    rt.physical_input(rune::PhysicalInput::Modifiers(plain()));
    let new_side: Vec<String> = rt
        .state
        .focused
        .as_ref()
        .unwrap()
        .diff
        .hunks
        .iter()
        .flat_map(|hunk| {
            hunk.side_by_side
                .iter()
                .filter_map(|pair| pair.right.as_ref())
        })
        .map(|line| line.content.clone())
        .collect();
    assert_eq!(new_side.len(), LONG_LINES);
    assert_eq!(copy_text(&mut rt), Some(new_side.join("\n")));
}

#[test]
fn another_file_or_review_drops_the_selection() {
    let fx = create_rows_fixture(0);
    let mut rt = selection_runtime(&fx, LONG, DiffLayoutMode::SideBySide);
    let select = |rt: &mut Runtime<AppState>| {
        let from = text_start(code_rect(rt, DiffLayoutMode::SideBySide, DiffSide::New, 99));
        let to = text_end(code_rect(
            rt,
            DiffLayoutMode::SideBySide,
            DiffSide::New,
            101,
        ));
        drag_select(rt, from, to);
        assert!(rt.selected_text().is_some());
    };

    select(&mut rt);
    rt.update(|s, _| s.select_file(WIDE));
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(WIDE));
    assert_eq!(rt.selected_text(), None);
    assert_eq!(rt.state.code_selection_side, None);
    // With nothing selected, a copy takes the cursor's line of the new file.
    let copied = copy_text(&mut rt).unwrap_or_default();
    assert!(!copied.contains("line_99"), "{copied:?}");

    rt.update(|s, _| s.select_file(LONG));
    settle_frames(&mut rt);
    select(&mut rt);
    // The other layout: the same lines, in other rows.
    window_key(&mut rt, Key::Text("s".into()), plain());
    settle_frames(&mut rt);
    assert_eq!(rt.state.diff_layout, DiffLayoutMode::Unified);
    assert_eq!(rt.selected_text(), None);
    assert_eq!(rt.state.code_selection_side, None);
    rt.update(|s, _| s.diff_layout = DiffLayoutMode::SideBySide);
    settle_frames(&mut rt);
    rt.frame(1.0);
    settle_frames(&mut rt);

    select(&mut rt);
    // Another review: the branch's commits read as a range between two revisions.
    rt.update(|s, _| {
        s.set_target(DiffTarget::Range {
            base: "main".into(),
            head: "feat/rows".into(),
            name: None,
        })
    });
    settle_frames(&mut rt);
    assert!(rt.state.startup_error.is_none() && rt.state.config.target.range_head().is_some());
    assert_eq!(rt.selected_text(), None);
    assert_eq!(rt.state.code_selection_side, None);

    // Another repository.
    rt.update(|s, _| {
        s.set_target(DiffTarget::BranchAndWorkingTree);
        s.select_file(LONG);
    });
    settle_frames(&mut rt);
    rt.frame(1.0);
    settle_frames(&mut rt);
    select(&mut rt);
    let other = create_fixture();
    rt.update(|s, _| s.open_repository(other.config.repo_path.clone()));
    settle_frames(&mut rt);
    assert_eq!(
        open_repository_path(&rt.state),
        Some(canonical(&other.config.repo_path))
    );
    assert_eq!(rt.selected_text(), None);
    assert_eq!(rt.state.code_selection_side, None);
}

#[test]
fn copy_without_a_selection_takes_the_cursor_line_in_the_main_pane() {
    let fx = create_rows_fixture(0);
    let mut rt = selection_runtime(&fx, LONG, DiffLayoutMode::SideBySide);
    rt.update(|s, tx| {
        s.active_diff_cursor = Some((DiffSide::New, 100, None));
        s.focus_pane(FocusPane::Diff, tx);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        copy_text(&mut rt).as_deref(),
        Some("    let changed_100 = 100 + 1;")
    );
    assert_eq!(rt.state.status_message.as_deref(), Some("Copied line 100"));
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::Old, 100, None)));
    assert_eq!(
        copy_text(&mut rt).as_deref(),
        Some("    let line_100 = 100;")
    );

    // Only in the main pane.
    rt.update(|s, tx| s.focus_pane(FocusPane::Files, tx));
    rt.frame(1.0 / 60.0);
    assert_eq!(copy_text(&mut rt), None);

    // A line too long to draw whole is copied whole, by the cursor and by a selection that
    // runs to where it is cut; the note in place of the rest is never copied.
    let mut rt = selection_runtime(&fx, BUNDLE, DiffLayoutMode::Unified);
    let whole = "a".repeat(BUNDLE_LINE_CHARS);
    let line = code_rect(&rt, DiffLayoutMode::Unified, DiffSide::New, 1);
    drag_select(&mut rt, text_start(line), text_end(line));
    assert_eq!(copy_text(&mut rt), Some(whole.clone()));
    rt.update(|s, tx| {
        s.active_diff_cursor = Some((DiffSide::New, 1, None));
        s.focus_pane(FocusPane::Diff, tx);
    });
    click_times(&mut rt, (line[0] + 2.0, line[1] + 4.0), 1);
    assert_eq!(copy_text(&mut rt), Some(whole));
}

#[test]
fn the_source_view_copies_its_lines() {
    let fx = create_rows_fixture(0);
    let mut rt = selection_runtime(&fx, LONG, DiffLayoutMode::Unified);
    rt.update(|s, _| {
        s.toggle_diff_source_mode();
        s.settle();
    });
    settle_frames(&mut rt);
    let line = |rt: &Runtime<AppState>, n: u32| {
        let row = format!("/{}/", crate::source_line_element_key(n));
        rt.elements()
            .into_iter()
            .find(|e| {
                !e.exiting
                    && e.path.contains(&row)
                    && e.key.as_deref() == Some(crate::copy_ui::CODE_NEW_KEY)
            })
            .map(|e| e.rect)
            .unwrap_or_else(|| panic!("no line {n}"))
    };
    let from = text_start(line(&rt, 2));
    let to = text_end(line(&rt, 4));
    drag_select(&mut rt, from, to);
    assert_eq!(
        copy_text(&mut rt).as_deref(),
        Some("    let line_2 = 2;\n    let line_3 = 3;\n    let line_4 = 4;")
    );
}

#[test]
fn a_copy_longer_than_rune_collects_says_so() {
    let fx = create_fixture();
    let repo = fx.config.repo_path.clone();
    let lines = 12_000;
    let text = |edited: bool| -> String {
        (1..=lines)
            .map(|n| match (edited, n == 1) {
                (true, true) => "first line, edited\n".to_string(),
                _ => format!("line {n}\n"),
            })
            .collect()
    };
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} failed");
    };
    git(&["checkout", "-q", "main"]);
    std::fs::write(repo.join("big.txt"), text(false)).unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "big"]);
    git(&["checkout", "-q", "feat/safe-discount"]);
    git(&["merge", "-q", "main", "-m", "merge main"]);
    std::fs::write(repo.join("big.txt"), text(true)).unwrap();

    let mut rt = selection_runtime(&fx, "big.txt", DiffLayoutMode::Unified);
    rt.update(|s, _| {
        s.toggle_full_context();
        s.settle();
    });
    scroll_main_to(&mut rt, 0.0);
    rt.frame(1.0);
    settle_frames(&mut rt);
    let at = text_start(code_rect(&rt, DiffLayoutMode::Unified, DiffSide::New, 2));
    click_times(&mut rt, at, 1);
    window_key(&mut rt, Key::Command('a'), cmd());
    let copied = copy_text(&mut rt).expect("copied");
    let count = copied.lines().count();
    assert!(count < lines, "{count}");
    assert!(
        copied.starts_with("line 1\nfirst line, edited\nline 2\n"),
        "{:?}",
        &copied[..40]
    );
    assert_eq!(
        rt.state.status_message,
        Some(format!(
            "Copied the first {count} lines: the selection is longer than can be copied at once"
        ))
    );
}

// ----- Crash guard: the notice about a crash of an earlier run -----------------------------------

/// A crash directory with one unread report of the desktop app, written as the hook writes it.
fn crash_dir_with_report(text: &str) -> (TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("crashes");
    glintdiff_core::crash::write_report(&dir, crate::crash_ui::CRASH_APP, text, chrono::Utc::now())
        .expect("report written");
    (tmp, dir)
}

fn unread_crashes(dir: &Path) -> glintdiff_core::crash::UnreadReports {
    glintdiff_core::crash::unread_reports(dir, crate::crash_ui::CRASH_APP)
}

#[test]
fn a_crash_report_is_offered_viewed_copied_and_not_offered_again() {
    use crate::crash_ui::*;
    let fx = create_fixture();
    let (_tmp, dir) = crash_dir_with_report("GlintDiff crash report\n\nApp: glintdiff-gui 1.0\n");
    // Another app's report is not this one's to offer.
    glintdiff_core::crash::write_report(&dir, "glintdiff", "tui", chrono::Utc::now()).unwrap();

    let state = AppState::from_config(fx.config.clone(), false).with_crash_reports_in(dir.clone());
    let mut rt = window_runtime(state);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.find(CRASH_NOTICE_KEY).is_some(),
        "the notice shows over the review"
    );
    assert!(rt.find(CRASH_DIALOG_KEY).is_none());
    // Showing it marks nothing: a window closed now offers it again.
    assert!(unread_crashes(&dir).newest.is_some());

    click(&mut rt, CRASH_VIEW_KEY);
    settle(&mut rt);
    assert!(rt.find(CRASH_DIALOG_KEY).is_some());
    assert!(rt.find(CRASH_TEXT_KEY).is_some());
    // Viewing it is handling it.
    assert_eq!(unread_crashes(&dir), Default::default());
    // The other app's report is left alone.
    assert!(
        glintdiff_core::crash::unread_reports(&dir, "glintdiff")
            .newest
            .is_some()
    );

    click(&mut rt, "crash-dialog-copy");
    settle(&mut rt);
    assert_eq!(
        clipboard.text().as_deref().map(String::as_str),
        Some("GlintDiff crash report\n\nApp: glintdiff-gui 1.0\n")
    );

    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.crash_report_open());
    assert!(rt.find(CRASH_DIALOG_KEY).is_none());
    // The notice stays until it is dismissed.
    assert!(rt.find(CRASH_NOTICE_KEY).is_some());

    click(&mut rt, CRASH_REPORT_KEY);
    settle(&mut rt);
    let urls = rt.take_url_requests();
    assert_eq!(urls.len(), 1, "{urls:?}");
    assert!(urls[0].starts_with("https://github.com/niklasfp/glintdiff/issues/new?title="));

    click(&mut rt, CRASH_DISMISS_KEY);
    settle(&mut rt);
    assert!(rt.find(CRASH_NOTICE_KEY).is_none());
    assert!(rt.state.crash_report().is_none());

    // The next start has nothing to offer.
    let next = AppState::from_config(fx.config.clone(), false).with_crash_reports_in(dir);
    assert!(next.crash_report().is_none());
}

#[test]
fn dismissing_the_crash_notice_on_the_start_page_marks_every_unread_report() {
    use crate::crash_ui::*;
    let fx = create_fixture();
    let (_tmp, dir) = crash_dir_with_report("first");
    glintdiff_core::crash::write_report(&dir, CRASH_APP, "second", chrono::Utc::now()).unwrap();

    let mut state = AppState::from_config(fx.config.clone(), false);
    state.start_page_scene(false);
    let state = state.with_crash_reports_in(dir.clone());
    assert_eq!(
        state.crash_report().map(|r| r.text.as_str()),
        Some("second")
    );
    assert_eq!(state.earlier_crash_reports(), 1);
    let mut rt = window_runtime(state);
    assert!(rt.find("start-page").is_some());
    assert!(
        rt.find(CRASH_NOTICE_KEY).is_some(),
        "the notice shows on the start page"
    );

    click(&mut rt, CRASH_DISMISS_KEY);
    settle(&mut rt);
    assert!(rt.find(CRASH_NOTICE_KEY).is_none());
    assert_eq!(unread_crashes(&dir), Default::default());
}

#[test]
fn the_crash_check_answers_off_the_ui_thread_and_without_a_report_shows_nothing() {
    use crate::crash_ui::*;
    let fx = create_fixture();
    let (_tmp, dir) = crash_dir_with_report("found later");
    let state = AppState::from_config(fx.config.clone(), false)
        .load_in_background()
        .with_crash_reports_in(dir);
    let mut rt = window_runtime(state);
    rt.poll = Some(crate::poll_state);
    for _ in 0..200 {
        rt.frame(1.0 / 60.0);
        if rt.find(CRASH_NOTICE_KEY).is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(rt.find(CRASH_NOTICE_KEY).is_some());
    assert_eq!(
        rt.state.crash_report().map(|r| r.text.as_str()),
        Some("found later")
    );

    // An empty or missing directory: no notice, and nothing is created.
    let empty = tempfile::tempdir().unwrap();
    let missing = empty.path().join("crashes");
    let state =
        AppState::from_config(fx.config.clone(), false).with_crash_reports_in(missing.clone());
    assert!(state.crash_report().is_none());
    assert!(!missing.exists());
    // A state without a crash directory never looks.
    let state = AppState::from_config(fx.config.clone(), false).with_crash_check();
    assert!(state.crash_report().is_none());
    // A window looks in the state directory of its paths: here a scratch home directory.
    let home = tempfile::tempdir().unwrap();
    let paths = glintdiff_core::config_paths::ConfigPaths::from_env(
        &glintdiff_core::config_paths::PathEnv {
            platform: glintdiff_core::config_paths::Platform::Unix,
            home: Some(home.path().to_path_buf()),
            ..Default::default()
        },
    );
    let crash_dir = paths.crash_dir().unwrap().to_path_buf();
    assert!(crash_dir.starts_with(home.path()));
    glintdiff_core::crash::write_report(
        &crash_dir,
        CRASH_APP,
        "in the state dir",
        chrono::Utc::now(),
    )
    .unwrap();
    let state = AppState::from_config_at(fx.config.clone(), &paths, false).with_crash_check();
    assert_eq!(
        state.crash_report().map(|r| r.text.as_str()),
        Some("in the state dir")
    );
}

#[test]
fn the_crash_scenes_show_the_notice_and_the_report_in_both_themes() {
    use crate::crash_ui::*;
    let fx = create_fixture();
    for dark in [true, false] {
        let mut rt = runtime(AppState::from_config(fx.config.clone(), false), dark);
        let scene = |name: &str| SCENES.iter().find(|(n, _)| *n == name).unwrap().1;
        rt.update(|s, _| scene(crate::CRASH_NOTICE_SCENE)(s));
        rt.frame(1.0 / 60.0);
        assert!(rt.find(CRASH_NOTICE_KEY).is_some());
        assert!(rt.find(CRASH_DIALOG_KEY).is_none());
        rt.update(|s, _| scene(crate::CRASH_REPORT_SCENE)(s));
        rt.frame(2.0 / 60.0);
        assert!(rt.find(CRASH_DIALOG_KEY).is_some());
        assert!(rt.find(CRASH_TEXT_KEY).is_some());
    }
}

#[test]
fn the_crash_notice_stays_through_a_switch_of_repository() {
    use crate::crash_ui::*;
    let fx = create_fixture();
    let (_tmp, dir) = crash_dir_with_report("before the switch");
    let mut rt = window_runtime(
        AppState::from_config(fx.config.clone(), false).with_crash_reports_in(dir.clone()),
    );
    rt.update(|s, _| s.close_repository());
    settle(&mut rt);
    assert!(rt.state.shows_start_page());
    assert!(rt.find(CRASH_NOTICE_KEY).is_some());
    let repo = fx.config.repo_path.clone();
    rt.update(|s, _| s.open_repository(repo));
    settle(&mut rt);
    assert!(!rt.state.shows_start_page());
    assert_eq!(
        rt.state.crash_report().map(|r| r.text.as_str()),
        Some("before the switch")
    );
    assert!(rt.find(CRASH_NOTICE_KEY).is_some());
    // Nothing was handled, so nothing was marked.
    assert!(unread_crashes(&dir).newest.is_some());
}

// ----- From a comment to its code ------------------------------------------------------------

/// The comments of the comment-jump tests, by what they are on.
struct JumpComments {
    long_800: i64,
    long_100: i64,
    long_old_range: i64,
    wide_file: i64,
    hunk: i64,
    past_end: i64,
    gone: i64,
    branch: i64,
}

/// The rows fixture with `src/wide.rs` in the pane, the side panel open on the Comments tab,
/// and a comment of every kind of anchor stored: on lines of `src/long.rs` far apart, on a
/// range of its old side, on `src/wide.rs` as a whole, on a hunk of `src/hunks.rs`, on a line
/// past the end of `src/long.rs`, on a file that is not among the changes, and on the branch.
fn comment_jump_runtime(fx: &Fixture) -> (Runtime<AppState>, JumpComments) {
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file(HUNKS);
    let hunk_hash = state.focused.as_ref().unwrap().diff.hunks[1]
        .hunk_hash
        .clone();
    let ws = state.workspace.as_ref().unwrap();
    let add = |path: Option<&str>,
               anchor_kind: AnchorKind,
               side: DiffSide,
               lines: Option<(u32, u32)>,
               hunk_hash: Option<String>,
               body: &str| {
        ws.store
            .add_comment(&NewComment {
                session_id: ws.session.id,
                path: path.map(str::to_string),
                anchor_kind,
                side,
                start_line: lines.map(|l| l.0),
                end_line: lines.map(|l| l.1),
                hunk_hash,
                label: "change".into(),
                blocking: false,
                body: body.into(),
                snippet: None,
            })
            .unwrap()
            .id
    };
    let new = DiffSide::New;
    let ids = JumpComments {
        long_800: add(
            Some(LONG),
            AnchorKind::Line,
            new,
            Some((800, 800)),
            None,
            "on 800",
        ),
        long_100: add(
            Some(LONG),
            AnchorKind::Line,
            new,
            Some((100, 100)),
            None,
            "on 100, see [the guide](https://example.com/guide)",
        ),
        long_old_range: add(
            Some(LONG),
            AnchorKind::Range,
            DiffSide::Old,
            Some((450, 452)),
            None,
            "on old 450 to 452",
        ),
        wide_file: add(Some(WIDE), AnchorKind::File, new, None, None, "about wide"),
        hunk: add(
            Some(HUNKS),
            AnchorKind::Hunk,
            new,
            None,
            Some(hunk_hash),
            "on a hunk",
        ),
        past_end: add(
            Some(LONG),
            AnchorKind::Line,
            new,
            Some((5000, 5000)),
            None,
            "gone line",
        ),
        gone: add(
            Some("src/gone.rs"),
            AnchorKind::Line,
            new,
            Some((3, 3)),
            None,
            "gone file",
        ),
        branch: add(None, AnchorKind::Branch, new, None, None, "on the branch"),
    };
    state.refresh_entries();
    state.select_file(WIDE);
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::Comments;
    let mut rt = window_runtime(state);
    settle_frames(&mut rt);
    (rt, ids)
}

#[test]
fn comment_cards_say_where_their_comment_is() {
    let fx = create_rows_fixture(0);
    let (rt, ids) = comment_jump_runtime(&fx);
    let location = |id: i64| {
        let key = format!("comment-location-{id}");
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting && e.path.contains(&key))
            .filter_map(|e| e.text)
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert!(
        location(ids.long_800).contains("line 800"),
        "{}",
        location(ids.long_800)
    );
    assert!(location(ids.long_800).contains("long.rs"));
    assert!(location(ids.long_old_range).contains("lines 450–452 (old)"));
    assert!(location(ids.wide_file).contains("file comment"));
    assert!(location(ids.hunk).contains("hunk"));
    assert!(location(ids.branch).contains("branch comment"));
    // Only the comment whose file is not among the changes is marked outdated.
    assert!(rt.find(&format!("comment-outdated-{}", ids.gone)).is_some());
    for id in [ids.long_800, ids.wide_file, ids.hunk, ids.branch] {
        assert!(rt.find(&format!("comment-outdated-{id}")).is_none(), "{id}");
    }
}

/// Whether the cursor line and the card of comment `id` are both in the diff pane.
fn line_and_card_show(rt: &Runtime<AppState>, side: DiffSide, line: u32, id: i64) -> bool {
    let scroll = crate::preview::DIFF_SCROLL_KEY;
    let card = rt
        .state
        .diff_comment_key(id)
        .expect("the diff shows the comment");
    row_is_visible(rt, scroll, &rt.state.diff_line_key(side, line))
        && row_is_visible(rt, scroll, &card)
}

#[test]
fn a_click_on_a_card_goes_to_its_line_in_another_file_and_the_same_file() {
    let fx = create_rows_fixture(0);
    let (mut rt, ids) = comment_jump_runtime(&fx);

    // Into another file, far down.
    click(&mut rt, &format!("comment-location-{}", ids.long_800));
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(LONG));
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 800)));
    assert!(line_and_card_show(&rt, DiffSide::New, 800, ids.long_800));
    assert_eq!(
        rt.state.comment_cursor,
        Some(CommentKey::Local(ids.long_800))
    );
    // It stays where it landed.
    let card = rt.state.diff_comment_key(ids.long_800).unwrap();
    lands_and_stays(&mut rt, crate::preview::DIFF_SCROLL_KEY, &card, "down");

    // Up, in the same file: the line above the card shows as well as the card.
    click(&mut rt, &format!("comment-location-{}", ids.long_100));
    settle_frames(&mut rt);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 100)));
    assert!(line_and_card_show(&rt, DiffSide::New, 100, ids.long_100));

    // A range of the old side lands on its first line.
    click(&mut rt, &format!("comment-location-{}", ids.long_old_range));
    settle_frames(&mut rt);
    assert_eq!(cursor_line(&rt), Some((DiffSide::Old, 450)));
    assert!(line_and_card_show(
        &rt,
        DiffSide::Old,
        450,
        ids.long_old_range
    ));

    // A hunk: its first changed line.
    click(&mut rt, &format!("comment-location-{}", ids.hunk));
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(HUNKS));
    let (side, line) = cursor_line(&rt).unwrap();
    assert_eq!((side, line), (DiffSide::New, 80));
    assert!(line_and_card_show(&rt, side, line, ids.hunk));

    // A comment on a file as a whole: its card at the top of the file's diff. Its card in the
    // side panel is below the fold: scrolled to first, as a reader would.
    let wide_card = crate::comments_ui::comment_card_key(ids.wide_file);
    rt.update(|_, tx| tx.scroll_into_view(wide_card));
    settle_frames(&mut rt);
    click(&mut rt, &format!("comment-location-{}", ids.wide_file));
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(WIDE));
    let card = rt.state.diff_comment_key(ids.wide_file).unwrap();
    assert!(row_is_visible(&rt, crate::preview::DIFF_SCROLL_KEY, &card));

    // `Ctrl-o` goes back through the jumps.
    rt.update(|s, tx| s.jump_back(Some(tx)));
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(HUNKS));
}

#[test]
fn a_comment_whose_place_is_gone_says_so_and_moves_nothing() {
    let fx = create_rows_fixture(0);
    let (mut rt, ids) = comment_jump_runtime(&fx);
    rt.update(|s, tx| s.jump_to_comment(ids.long_100, Some(tx)));
    settle_frames(&mut rt);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 100)));

    // A line past the end of the file: the cursor stays on its line.
    rt.update(|s, tx| s.jump_to_comment(ids.past_end, Some(tx)));
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(LONG));
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 100)));
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("Line 5000") && said.contains(LONG), "{said}");

    // The branch: nothing to go to.
    rt.update(|s, tx| s.jump_to_comment(ids.branch, Some(tx)));
    assert_eq!(focused_path(&rt.state), Some(LONG));
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(glintdiff_core::comment_location::BRANCH_COMMENT_MESSAGE)
    );

    // A file that is not among the changes (nor in the repository): said, never guessed.
    rt.update(|s, tx| s.jump_to_comment(ids.gone, Some(tx)));
    settle_frames(&mut rt);
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("src/gone.rs"), "{said}");
    assert_eq!(focused_path(&rt.state), Some(LONG));
    assert_eq!(rt.state.selected_path.as_deref(), Some(LONG));
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 100)));
}

#[test]
fn the_comments_tab_keys_move_jump_resolve_and_reopen() {
    let fx = create_rows_fixture(0);
    let (mut rt, ids) = comment_jump_runtime(&fx);
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    rest(&mut rt);
    assert_eq!(rt.state.comment_cursor_index(), Some(0));

    // `j` / `k` move the cursor through the list as it is drawn; `G` and `gg` go to the ends.
    let order: Vec<i64> = rt.state.all_comments.iter().map(|c| c.id).collect();
    assert_eq!(order.len(), 8);
    text_key(&mut rt, "j");
    assert_eq!(rt.state.comment_cursor, Some(CommentKey::Local(order[1])));
    text_key(&mut rt, "k");
    assert_eq!(rt.state.comment_cursor, Some(CommentKey::Local(order[0])));
    text_key(&mut rt, "G");
    assert_eq!(rt.state.comment_cursor, Some(CommentKey::Local(order[7])));
    text_key(&mut rt, "g");
    text_key(&mut rt, "g");
    assert_eq!(rt.state.comment_cursor, Some(CommentKey::Local(order[0])));
    // Moving the cursor never moves the main pane.
    assert_eq!(focused_path(&rt.state), Some(WIDE));

    // `R` resolves and `o` reopens the comment under the cursor.
    let at = order.iter().position(|&id| id == ids.long_100).unwrap();
    for _ in 0..at {
        text_key(&mut rt, "j");
    }
    text_key(&mut rt, "R");
    settle_frames(&mut rt);
    let state_of = |rt: &Runtime<AppState>, id: i64| {
        rt.state
            .all_comments
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.state)
    };
    assert_eq!(
        state_of(&rt, ids.long_100),
        Some(glintdiff_core::store::CommentState::Resolved)
    );
    assert_eq!(
        rt.state.comment_cursor,
        Some(CommentKey::Local(ids.long_100)),
        "the cursor stays on it"
    );
    text_key(&mut rt, "o");
    settle_frames(&mut rt);
    assert_eq!(
        state_of(&rt, ids.long_100),
        Some(glintdiff_core::store::CommentState::Open)
    );
    // Still the side panel's `o`: the main pane did not switch to its source.
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Diff);

    // `Enter` jumps.
    press(&mut rt, Key::Enter, plain());
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(LONG));
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 100)));

    // With the main pane focused, `R` / `o` are not the Comments tab's.
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    text_key(&mut rt, "o");
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
}

#[test]
fn resolve_links_and_a_selection_in_a_card_do_not_jump() {
    let fx = create_rows_fixture(0);
    let (mut rt, ids) = comment_jump_runtime(&fx);
    let tab_card =
        |rt: &Runtime<AppState>, id: i64| rt.find(&format!("comment-card-{id}")).expect("the card");
    let _ = tab_card(&rt, ids.long_800);

    // Resolve on a card of another file.
    click(&mut rt, &format!("resolve-btn-{}", ids.long_800));
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(WIDE));
    assert_eq!(
        rt.state
            .all_comments
            .iter()
            .find(|c| c.id == ids.long_800)
            .map(|c| c.state),
        Some(glintdiff_core::store::CommentState::Resolved)
    );

    // A selection dragged across a card's body.
    let body = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.path.contains(&format!("comment-card-{}", ids.long_100)))
        .find(|e| e.path.contains("comment-body") && e.rect[2] > 20.0)
        .map(|e| e.rect)
        .expect("the body of the card");
    let from = text_start(body);
    drag_select(&mut rt, from, (from.0 + 40.0, from.1));
    settle_frames(&mut rt);
    assert_eq!(
        focused_path(&rt.state),
        Some(WIDE),
        "a selection is not a jump"
    );
}

#[test]
fn a_link_in_a_card_opens_the_link_and_does_not_jump() {
    let fx = create_rows_fixture(0);
    let (mut rt, _ids) = comment_jump_runtime(&fx);
    click(&mut rt, "https://example.com/guide");
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(WIDE));
    assert!(rt.state.comment_cursor.is_none());
}

#[test]
fn pull_request_threads_jump_where_they_map_and_say_why_not() {
    use chrono::Utc;
    use glintdiff_core::providers::{PrReviewThread, PrThreadComment, PullRequestInfo};

    let fx = create_rows_fixture(0);
    let (mut rt, _ids) = comment_jump_runtime(&fx);
    let thread = |path: &str, line: Option<u32>, side: DiffSide| PrReviewThread {
        id: format!("PRRT_{path}:{}", line.unwrap_or(0)),
        path: path.into(),
        line,
        side,
        is_resolved: false,
        comments: vec![PrThreadComment {
            id: "PRRC_1".into(),
            author: "reviewer".into(),
            body: "A remark.".into(),
            created_at: Utc::now(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut context = rt.state.external.clone();
    context.pull_request = Some(PullRequestInfo {
        provider: "github".into(),
        number: 7,
        url: "https://github.com/acme/platform/pull/7".into(),
        title: "PROJ-7: Rows".into(),
        body: String::new(),
        base_ref: "main".into(),
        head_ref: "feature/proj-7-rows".into(),
        state: "open".into(),
        checks: Vec::new(),
        threads: vec![
            thread(LONG, Some(450), DiffSide::Old),
            thread(WIDE, None, DiffSide::New),
            thread(LONG, Some(9_000), DiffSide::New),
            thread("src/elsewhere.rs", Some(3), DiffSide::New),
            thread(LONG, Some(800), DiffSide::New),
            PrReviewThread {
                id: "PRRT_outdated".into(),
                original_line: Some(460),
                is_outdated: true,
                ..thread(LONG, None, DiffSide::Old)
            },
        ],
        fetched_at: Utc::now(),
        ..Default::default()
    });
    rt.update(|s, _| {
        s.set_external(context);
        s.inspector_tab = crate::InspectorTab::PrAndIssues;
    });
    settle_frames(&mut rt);

    // On a line of the old side of a changed file: that line.
    click(&mut rt, "pr-thread-0");
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(LONG));
    assert_eq!(cursor_line(&rt), Some((DiffSide::Old, 450)));
    let line = rt.state.diff_line_key(DiffSide::Old, 450);
    assert!(row_is_visible(&rt, crate::preview::DIFF_SCROLL_KEY, &line));

    // A line the file does not have: said, the cursor stays, and the thread's card is at the
    // top of the file with the reason.
    rt.update(|s, tx| s.jump_to_pr_thread(&format!("PRRT_{LONG}:9000"), Some(tx)));
    settle_frames(&mut rt);
    assert_eq!(cursor_line(&rt), Some((DiffSide::Old, 450)));
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(glintdiff_core::review_threads::Unplaced::LineNotInDiff.sentence())
    );
    let card = rt
        .state
        .diff_thread_key(&format!("PRRT_{LONG}:9000"))
        .expect("the card of the thread");
    assert!(row_is_visible(&rt, crate::preview::DIFF_SCROLL_KEY, &card));

    // A file that is not among the changes: said, nothing opened.
    rt.update(|s, tx| s.jump_to_pr_thread("PRRT_src/elsewhere.rs:3", Some(tx)));
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(LONG));
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("src/elsewhere.rs"), "{said}");

    // On a file as a whole: the file.
    rt.update(|s, tx| s.jump_to_pr_thread(&format!("PRRT_{WIDE}:0"), Some(tx)));
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(WIDE));

    // A thread is shown in the diff, also when its file is open in Source view.
    rt.update(|s, _| s.open_repo_file(LONG, true));
    settle_frames(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    rt.update(|s, tx| s.jump_to_pr_thread(&format!("PRRT_{LONG}:800"), Some(tx)));
    settle_frames(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Diff);
    assert_eq!(focused_path(&rt.state), Some(LONG));
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 800)));

    // An outdated thread without its hunk to compare: not put on the line it was written on,
    // and the status line says why.
    rt.update(|s, tx| s.jump_to_pr_thread("PRRT_outdated", Some(tx)));
    settle_frames(&mut rt);
    assert_ne!(cursor_line(&rt), Some((DiffSide::Old, 460)));
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(glintdiff_core::review_threads::Unplaced::Outdated.sentence())
    );
}

/// The threads of a canned pull request on the files of the rows fixture: one open on line
/// 800 of the long file, one resolved on the wide file as a whole, one outdated on the long
/// file whose line reads otherwise now, and one on a file that is not among the changes.
fn github_threads_context(
    rt: &Runtime<AppState>,
) -> glintdiff_core::providers::ExternalReviewContext {
    use chrono::Utc;
    use glintdiff_core::providers::{PrReviewThread, PrThreadComment, PullRequestInfo};

    let comment = |id: &str, body: &str| PrThreadComment {
        id: id.into(),
        author: "reviewer".into(),
        body: body.into(),
        created_at: Utc::now(),
        url: Some(format!(
            "https://github.com/acme/platform/pull/7#discussion_{id}"
        )),
        ..Default::default()
    };
    let thread = |id: &str, path: &str, line: Option<u32>| PrReviewThread {
        id: id.into(),
        path: path.into(),
        line,
        side: DiffSide::New,
        comments: vec![comment(&format!("{id}-1"), &format!("Remark {id}."))],
        ..Default::default()
    };
    let mut resolved = thread("gh-file", WIDE, None);
    resolved.is_resolved = true;
    resolved.comments.push(comment("gh-file-2", "Fixed."));
    let mut outdated = thread("gh-old", LONG, None);
    outdated.is_outdated = true;
    outdated.original_line = Some(100);
    outdated.diff_hunk = Some("@@ -99,2 +99,2 @@\n line 99 as it was\n+line 100 as it was".into());
    let mut context = rt.state.external.clone();
    context.pull_request = Some(PullRequestInfo {
        provider: "github".into(),
        number: 7,
        url: "https://github.com/acme/platform/pull/7".into(),
        title: "PROJ-7: Rows".into(),
        base_ref: "main".into(),
        head_ref: "feature/proj-7-rows".into(),
        state: "open".into(),
        threads: vec![
            thread("gh-800", LONG, Some(800)),
            resolved,
            outdated,
            thread("gh-gone", "src/elsewhere.rs", Some(3)),
        ],
        fetched_at: Utc::now(),
        ..Default::default()
    });
    context
}

#[test]
fn github_threads_are_cards_in_the_diff_where_they_are_placed() {
    use crate::rows::DiffRow;

    let fx = create_rows_fixture(0);
    let (mut rt, _ids) = comment_jump_runtime(&fx);
    let context = github_threads_context(&rt);
    rt.update(|s, _| s.set_external(context));
    rt.update(|s, tx| s.jump_to_thread("gh-800", Some(tx)));
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(LONG));
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 800)));

    // The open thread is under its line, after the reviewer's own card there.
    let rows = rt.state.diff_rows();
    let line_row = rows.row_of_line(DiffSide::New, 800).expect("line 800");
    let after: Vec<DiffRow> = rows.rows()[line_row + 1..]
        .iter()
        .copied()
        .take_while(|r| r.is_card())
        .collect();
    assert!(
        matches!(after.first(), Some(DiffRow::LineComment { .. })),
        "{after:?}"
    );
    let threads: Vec<&str> = after
        .iter()
        .filter_map(|r| rows.thread_id_of_row(*r))
        .collect();
    assert_eq!(threads, ["gh-800"]);
    let card = rt.state.diff_thread_key("gh-800").unwrap();
    assert!(row_is_visible(&rt, crate::preview::DIFF_SCROLL_KEY, &card));
    assert!(rt.find("thread-github-gh-800").is_some());
    assert!(
        rt.find("thread-folded-gh-800").is_none(),
        "an open thread is whole"
    );

    // The outdated thread has no line here: above the hunks, folded, with the reason.
    rt.update(|s, tx| s.jump_to_thread("gh-old", Some(tx)));
    settle_frames(&mut rt);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(glintdiff_core::review_threads::Unplaced::Outdated.sentence())
    );
    assert_eq!(
        cursor_line(&rt),
        Some((DiffSide::New, 800)),
        "the cursor stays"
    );
    assert!(rt.find("thread-unplaced-gh-old").is_some());
    assert!(rt.find("thread-folded-gh-old").is_some());

    // Its chevron opens it, and opens it only on screen: the rows stay the rows.
    let before = rt.state.diff_rows();
    click(&mut rt, "thread-fold-btn-gh-old");
    settle_frames(&mut rt);
    assert!(rt.find("thread-folded-gh-old").is_none());
    assert_eq!(*rt.state.diff_rows(), *before);

    // `z` on line 800 folds the cards under it, the thread's too.
    rt.update(|s, tx| s.focus_pane(FocusPane::Diff, tx));
    text_key(&mut rt, "z");
    settle_frames(&mut rt);
    assert!(rt.find("thread-folded-gh-800").is_some());

    // The resolved thread on the wide file as a whole: at the top of its diff, folded.
    rt.update(|s, tx| s.jump_to_thread("gh-file", Some(tx)));
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(WIDE));
    assert!(matches!(
        rt.state.diff_rows().rows().first(),
        Some(DiffRow::FileComment { .. } | DiffRow::FileThread { .. })
    ));
    assert!(rt.find("thread-resolved-gh-file").is_some());
    assert!(rt.find("thread-folded-gh-file").is_some());

    // A thread on a file that is not among the changes moves nothing.
    rt.update(|s, tx| s.jump_to_thread("gh-gone", Some(tx)));
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(WIDE));
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("src/elsewhere.rs"), "{said}");
}

#[test]
fn the_comments_tab_lists_github_threads_and_h_picks_which() {
    use glintdiff_core::review_threads::CommentFilter;

    let fx = create_rows_fixture(0);
    let (mut rt, _ids) = comment_jump_runtime(&fx);
    let local = rt.state.all_comments.len();
    let context = github_threads_context(&rt);
    rt.update(|s, _| {
        s.set_external(context);
        s.inspector_open = true;
        s.inspector_tab = crate::InspectorTab::Comments;
    });
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    rest(&mut rt);
    assert_eq!(rt.state.comment_entries().len(), local + 4);
    assert!(rt.find("comment-filter-all").is_some());
    assert_eq!(
        text_of_key(&rt, "comment-count"),
        format!("{local} + 4 GitHub")
    );

    // `H` goes All, Mine, GitHub, All.
    text_key(&mut rt, "H");
    assert_eq!(rt.state.comment_filter, CommentFilter::Mine);
    assert_eq!(rt.state.comment_entries().len(), local);
    text_key(&mut rt, "H");
    assert_eq!(rt.state.comment_filter, CommentFilter::GitHub);
    assert_eq!(rt.state.comment_entries().len(), 4);
    rest(&mut rt);
    assert!(rt.find("comment-card-gh-gh-800").is_some());
    assert!(
        rt.find(&crate::comments_ui::comment_card_key(
            rt.state.all_comments[0].id
        ))
        .is_none()
    );

    // The cursor is on a thread: `U` changes nothing and says where a thread is edited, and
    // `R` asks GitHub only for what GitHub lets the reviewer do (here nothing).
    text_key(&mut rt, "G");
    let last = rt.state.cursor_entry();
    let Some(CommentKey::GitHub(last)) = last else {
        panic!("{last:?}");
    };
    text_key(&mut rt, "U");
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(glintdiff_core::review_threads::ON_GITHUB_MESSAGE)
    );
    text_key(&mut rt, "R");
    let thread = rt.state.pr_thread(&last).unwrap();
    assert_eq!(
        rt.state.status_message.as_deref(),
        glintdiff_core::thread_actions::ThreadAction::Resolve.refusal(thread)
    );
    assert!(rt.state.thread_dialog.is_none());

    // `Enter` on the thread on line 800 goes there.
    text_key(&mut rt, "g");
    text_key(&mut rt, "g");
    let first = rt.state.cursor_entry();
    let Some(CommentKey::GitHub(id)) = first else {
        panic!("{first:?}");
    };
    let line = rt.state.pr_thread(&id).and_then(|t| t.line);
    press(&mut rt, Key::Enter, plain());
    settle_frames(&mut rt);
    if line == Some(800) {
        assert_eq!(cursor_line(&rt), Some((DiffSide::New, 800)));
    }
    assert_eq!(rt.state.comment_cursor, Some(CommentKey::GitHub(id)));

    // A press on a chip picks its filter.
    click(&mut rt, "comment-filter-all");
    settle_frames(&mut rt);
    assert_eq!(rt.state.comment_filter, CommentFilter::All);

    // `H` is the Comments tab's: on another tab it does nothing.
    rt.update(|s, _| s.inspector_tab = crate::InspectorTab::PrAndIssues);
    text_key(&mut rt, "H");
    assert_eq!(rt.state.comment_filter, CommentFilter::All);
}

#[test]
fn without_github_threads_h_does_nothing_and_a_filter_picked_before_lists_everything() {
    use glintdiff_core::review_threads::CommentFilter;

    let fx = create_rows_fixture(0);
    let (mut rt, _ids) = comment_jump_runtime(&fx);
    let local = rt.state.all_comments.len();
    assert!(local > 0);
    let with_threads = github_threads_context(&rt);
    let mut without = with_threads.clone();
    if let Some(pr) = without.pull_request.as_mut() {
        pr.threads.clear();
    }
    rt.update(|s, _| {
        s.inspector_open = true;
        s.inspector_tab = crate::InspectorTab::Comments;
    });
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    rest(&mut rt);

    // No threads: no chips, and `H` picks nothing.
    assert!(rt.find("comment-filter-all").is_none());
    text_key(&mut rt, "H");
    assert_eq!(rt.state.comment_filter, CommentFilter::All);

    // GitHub picked, then a sync without threads: every comment is listed again.
    rt.update(|s, _| s.set_external(with_threads));
    text_key(&mut rt, "H");
    text_key(&mut rt, "H");
    assert_eq!(rt.state.comment_filter, CommentFilter::GitHub);
    rt.update(|s, _| s.set_external(without));
    rest(&mut rt);
    assert!(rt.find("comment-filter-all").is_none());
    assert_eq!(rt.state.comment_entries().len(), local);
    let first = rt.state.all_comments[0].id;
    assert!(
        rt.find(&crate::comments_ui::comment_card_key(first))
            .is_some()
    );

    // A review without comments says so, not what a filter left out.
    rt.update(|s, _| s.all_comments.clear());
    rest(&mut rt);
    assert_eq!(
        text_of_key(&rt, "comments-empty"),
        CommentFilter::All.empty_sentence()
    );
}

#[test]
fn another_review_forgets_the_thread_folds_and_the_filter() {
    use glintdiff_core::review_threads::{CommentFilter, ThreadFolds};

    let fx = create_rows_fixture(0);
    let (mut rt, _ids) = comment_jump_runtime(&fx);
    let context = github_threads_context(&rt);
    rt.update(|s, _| {
        s.set_external(context);
        s.toggle_thread_fold("gh-800");
        s.set_comment_filter(CommentFilter::GitHub);
    });
    assert_ne!(rt.state.thread_folds, ThreadFolds::default());
    rt.update(|s, _| {
        s.set_target(DiffTarget::Range {
            base: "main".into(),
            head: "feat/rows".into(),
            name: None,
        })
    });
    settle_frames(&mut rt);
    assert!(rt.state.config.target.range_head().is_some());
    assert_eq!(rt.state.thread_folds, ThreadFolds::default());
    assert_eq!(rt.state.comment_filter, CommentFilter::All);
}

#[test]
fn a_file_without_lines_shows_its_github_threads_under_its_comments() {
    use chrono::Utc;
    use glintdiff_core::providers::{PrReviewThread, PrThreadComment, PullRequestInfo};

    const BINARY: &str = "assets/broken.png";
    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = false;
    let own = store_file_comment(&state, BINARY, "Is this file meant to be here?");
    let mut context = state.external.clone();
    let thread = |id: &str, line: Option<u32>, url: &str| PrReviewThread {
        id: id.into(),
        path: BINARY.into(),
        line,
        side: DiffSide::New,
        comments: vec![PrThreadComment {
            id: format!("{id}-1"),
            author: "reviewer".into(),
            body: "Does this decode?".into(),
            created_at: Utc::now(),
            url: Some(url.into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    context.pull_request = Some(PullRequestInfo {
        provider: "github".into(),
        number: 7,
        url: "https://github.com/acme/platform/pull/7".into(),
        title: "PROJ-7: Assets".into(),
        state: "open".into(),
        threads: vec![
            thread(
                "gh-file",
                None,
                "https://github.com/acme/platform/pull/7#r1",
            ),
            thread("gh-line", Some(3), "javascript:alert(1)"),
        ],
        fetched_at: Utc::now(),
        ..Default::default()
    });
    state.refresh_entries();
    state.select_file(BINARY);
    let mut rt = window_runtime(state);
    rt.update(|s, _| s.set_external(context));
    settle_frames(&mut rt);
    assert!(rt.state.focused.as_ref().unwrap().has_no_lines());

    // Both threads are under the reviewer's own comment, the one on a line with its reason.
    let (own_top, _) = span_of_key(&rt, &format!("inline-comment-{own}")).expect("own comment");
    let (file_top, _) = span_of_key(&rt, "thread-card-gh-file").expect("the file's thread");
    let (line_top, _) = span_of_key(&rt, "thread-card-gh-line").expect("the line's thread");
    assert!(own_top < file_top && file_top < line_top);
    assert!(rt.find("thread-unplaced-gh-line").is_some());
    // A link only where it is a web address.
    assert!(rt.find("thread-open-gh-file").is_some());
    assert!(rt.find("thread-open-gh-line").is_none());
}

#[test]
fn the_pr_tab_shows_the_discussion_and_what_it_left_out() {
    let fx = create_issue_fixture();
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    let setup = SCENES
        .iter()
        .find(|(scene, _)| *scene == "pr-discussion")
        .expect("the pr-discussion scene")
        .1;
    rt.update(|s, _| setup(s));
    settle_frames(&mut rt);
    assert!(rt.find("pr-discussion-note-0").is_some());
    assert!(rt.find("pr-discussion-0").is_some());
    assert!(rt.find("pr-discussion-2").is_some());
    // Every body the tab shows was prepared when the context was set.
    let pr = rt.state.external.pull_request.clone().unwrap();
    for entry in pr.discussion_entries() {
        assert!(rt.state.comment_bodies.get(entry.body()).is_some());
    }
    for comment in pr.threads.iter().flat_map(|t| t.comments.iter()) {
        assert!(rt.state.comment_bodies.get(&comment.body).is_some());
    }
}

#[test]
fn a_citation_of_a_line_the_file_does_not_have_says_so() {
    use glintdiff_core::assistant::AssistantEvent;

    let fx = create_rows_fixture(0);
    let (mut rt, _ids) = comment_jump_runtime(&fx);
    rt.update(|s, _| {
        s.inspector_tab = crate::InspectorTab::Assistant;
        s.assistant.apply(&AssistantEvent::TextDelta(format!(
            "See {LONG}:800 and {LONG}:7000."
        )));
        s.assistant.finish(None);
    });
    settle_frames(&mut rt);
    click(&mut rt, "assistant-cite-0");
    settle_frames(&mut rt);
    assert_eq!(focused_path(&rt.state), Some(LONG));
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 800)));

    click(&mut rt, "assistant-cite-1");
    settle_frames(&mut rt);
    assert_eq!(cursor_line(&rt), Some((DiffSide::New, 800)));
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("Line 7000"), "{said}");

    // The same in the Source view: the line it does not have is said there too.
    rt.update(|s, _| s.open_repo_file(LONG, true));
    settle_frames(&mut rt);
    assert_eq!(rt.state.main_view_mode, crate::MainViewMode::Source);
    rt.state.status_message = None;
    click(&mut rt, "assistant-cite-1");
    settle_frames(&mut rt);
    assert_ne!(cursor_line(&rt), Some((DiffSide::New, 7000)));
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("Line 7000"), "{said}");
}

#[test]
fn a_comment_label_entry_that_cannot_be_used_is_said_in_the_status_bar_at_start() {
    use glintdiff_core::config::AppConfig;

    let fx = create_fixture();
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[comments]\nlabels = [{ name = \"nit\" }, { name = \"praise\", icon = \"star\" }]\n",
    )
    .unwrap();
    let app_config = AppConfig::load_from(&cfg_path).unwrap();
    let state = AppState::from_config_with_app_config(
        fx.config.clone(),
        app_config,
        glintdiff_core::theme::ThemeRegistry::builtin(),
        false,
    );
    assert_eq!(
        state.status_message.as_deref(),
        Some(
            "comments.labels[0] \"nit\": \"nit\" is a built-in label and cannot be redefined, skipped"
        )
    );
}

#[test]
fn a_label_the_theme_names_takes_its_colour_and_any_other_the_custom_one() {
    use crate::GuiTheme;
    use crate::theme::from_rgb;
    use glintdiff_core::theme::{Rgb, Theme};

    let mut core = Theme::dark();
    core.tags
        .named
        .insert("praise".into(), Rgb::from_hex(0x123456));
    let theme = GuiTheme::from_core(&core);
    assert_eq!(theme.tag_color("praise"), from_rgb(Rgb::from_hex(0x123456)));
    assert_eq!(theme.tag_color("security"), theme.tag_custom);
    assert_eq!(theme.tag_color("nit"), theme.tag_nit);
}

/// Whether an element keyed `key` is on screen.
fn key_shown(rt: &Runtime<AppState>, key: &str) -> bool {
    rt.elements()
        .into_iter()
        .any(|e| !e.exiting && e.key.as_deref() == Some(key))
}

/// The fixture's window with `praise` and `security` (which blocks) after the system labels.
fn runtime_with_custom_labels(fx: &Fixture) -> Runtime<AppState> {
    use glintdiff_core::comment_labels::{CustomLabel, LabelIcon};
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.comment_labels = LabelSet::with_custom([
        CustomLabel {
            name: "praise".to_string(),
            icon: LabelIcon::Star,
            blocking: false,
        },
        CustomLabel {
            name: "security".to_string(),
            icon: LabelIcon::Flag,
            blocking: true,
        },
    ]);
    window_runtime(state)
}

/// Types `text` one key at a time, as a person does.
fn type_keys(rt: &mut Runtime<AppState>, text: &str) {
    for ch in text.chars() {
        window_key(rt, Key::Text(ch.to_string()), plain());
    }
}

#[test]
fn the_composer_offers_the_configured_labels_and_a_typed_prefix_picks_one() {
    let fx = create_fixture();
    let mut rt = runtime_with_custom_labels(&fx);
    window_key(&mut rt, Key::Text("c".into()), plain());
    assert!(rt.state.composer_open);

    // The custom labels follow the system labels, each with its icon.
    let names: Vec<String> = ["blocker", "change", "question", "nit", "praise", "security"]
        .iter()
        .map(|l| text_of_key(&rt, &format!("{}-label", crate::views::composer_tag_key(l))))
        .collect();
    assert_eq!(
        names,
        ["Blocker", "Change", "Question", "Nit", "Praise", "Security"]
    );
    assert!(!key_shown(&rt, "composer-blocking"));

    // `praise:` and the space after it pick the label and leave the field empty.
    type_keys(&mut rt, "praise: ");
    assert_eq!(rt.state.composer_label.label(), "praise");
    assert_eq!(rt.state.composer_body.text, "");
    assert!(!key_shown(&rt, "composer-blocking"));

    // A decoration says whether it blocks, and the composer says so in words.
    type_keys(&mut rt, "nit (blocking): ");
    assert_eq!(rt.state.composer_label.label(), "nit");
    assert_eq!(rt.state.composer_body.text, "");
    assert_eq!(text_of_key(&rt, "composer-blocking"), "Blocking");

    // A word the settings do not have, and a prefix after other text, stay text.
    type_keys(&mut rt, "note: see nit: here");
    assert_eq!(rt.state.composer_label.label(), "nit");
    assert_eq!(rt.state.composer_body.text, "note: see nit: here");
    window_key(&mut rt, Key::Enter, plain());
    assert!(!rt.state.composer_open);
    let stored = rt
        .state
        .workspace
        .as_ref()
        .unwrap()
        .store
        .list_comments(rt.state.workspace.as_ref().unwrap().session.id, None)
        .unwrap();
    let saved = stored.iter().find(|c| c.label == "nit").unwrap();
    assert!(saved.blocking);
    assert_eq!(saved.body, "note: see nit: here");

    // The card says "Blocking" in words.
    rt.frame(1.0 / 60.0);
    assert_eq!(
        text_of_key(&rt, &format!("inline-comment-blocking-{}", saved.id)),
        "Blocking"
    );
}

#[test]
fn a_paste_into_the_empty_composer_takes_its_label_and_elsewhere_stays_text() {
    let fx = create_fixture();
    let mut rt = runtime_with_custom_labels(&fx);
    window_key(&mut rt, Key::Text("c".into()), plain());
    rt.paste("security: The token is logged.");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.composer_label.label(), "security");
    assert_eq!(rt.state.composer_body.text, "The token is logged.");
    assert_eq!(text_of_key(&rt, "composer-blocking"), "Blocking");

    rt.paste(" nit: also here");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.composer_label.label(), "security");
    assert_eq!(
        rt.state.composer_body.text,
        "The token is logged. nit: also here"
    );
}

#[test]
fn the_publish_dialog_requests_changes_for_a_blocking_comment_and_warns_on_approve() {
    use glintdiff_core::providers::ReviewVerdict;
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    rt.update(|s, _| {
        s.set_external(glintdiff_core::providers::sample_review_context());
        let path = s.focused.as_ref().unwrap().stat.path.clone();
        s.all_comments.splice(
            0..0,
            glintdiff_core::store::sample_located_comments(&path, 1),
        );
        s.open_publish_modal();
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.publish_verdict, ReviewVerdict::RequestChanges);
    assert_eq!(
        text_of_key(&rt, "publish-blocking-reason"),
        "1 blocking comment"
    );
    assert!(!key_shown(&rt, "publish-approve-warning"));

    // RequestChanges -> Comment -> Approve.
    window_key(&mut rt, Key::Tab, plain());
    window_key(&mut rt, Key::Tab, plain());
    assert_eq!(rt.state.publish_verdict, ReviewVerdict::Approve);
    assert_eq!(
        text_of_key(&rt, "publish-approve-warning"),
        "Approving with 1 blocking comment open."
    );
}

#[test]
fn the_publish_dialog_leaves_out_comments_that_are_on_github_already() {
    use glintdiff_core::providers::ReviewVerdict;
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    rt.update(|s, _| {
        s.set_external(glintdiff_core::providers::sample_review_context());
        let path = s.focused.as_ref().unwrap().stat.path.clone();
        s.all_comments = glintdiff_core::store::sample_located_comments(&path, 1);
        s.open_publish_modal();
    });
    rt.frame(1.0 / 60.0);
    let sends = text_of_key(&rt, "publish-sending");
    assert!(sends.contains(" — Sends "), "{sends}");
    assert!(!sends.contains("on GitHub already"), "{sends}");

    // Once every one of them went out in an earlier review, none is sent or counted again.
    rt.update(|s, _| {
        s.publish_open = false;
        for c in &mut s.all_comments {
            c.github_comment_id = Some("https://github.com/acme/platform/pull/7".into());
        }
        s.open_publish_modal();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.publish_verdict, ReviewVerdict::Comment);
    assert!(!key_shown(&rt, "publish-blocking-reason"));
    let sends = text_of_key(&rt, "publish-sending");
    assert!(
        sends.contains("No comments to send: only the verdict and the summary."),
        "{sends}"
    );
    assert!(sends.contains("on GitHub already and"), "{sends}");
}

#[test]
fn many_custom_labels_wrap_inside_the_composer() {
    use glintdiff_core::comment_labels::{CustomLabel, LabelIcon};
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    let names = [
        "suggestion",
        "todo",
        "thought",
        "typo",
        "security-review-needed",
        "performance-regression",
    ];
    state.comment_labels = LabelSet::with_custom(names.map(|name| CustomLabel {
        name: name.to_string(),
        icon: LabelIcon::Note,
        blocking: true,
    }));
    let mut rt = window_runtime(state);
    window_key(&mut rt, Key::Text("c".into()), plain());
    rt.update(|s, _| s.composer_label.select("typo"));
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }

    let [dialog_x, dialog_y, dialog_w, _] = rect_of_key(&rt, "comment-composer");
    let input_y = rect_of_key(&rt, crate::COMPOSER_INPUT_KEY)[1];
    let mut keys: Vec<String> = SystemLabel::ALL
        .iter()
        .map(|l| crate::views::composer_tag_key(l.as_str()))
        .chain(names.iter().map(|n| crate::views::composer_tag_key(n)))
        .collect();
    keys.push("composer-blocking".to_string());
    for key in keys {
        let [x, y, w, _] = rect_of_key(&rt, &key);
        assert!(
            x >= dialog_x && x + w <= dialog_x + dialog_w,
            "{key} at {x}..{} is outside the dialog at {dialog_x}..{}",
            x + w,
            dialog_x + dialog_w
        );
        assert!(y > dialog_y && y < input_y, "{key} is not above the field");
    }
}

#[test]
fn a_pasted_prefix_with_more_lines_leaves_no_line_break_in_the_field() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    window_key(&mut rt, Key::Text("c".into()), plain());
    rt.paste("nit: first line\nsecond line");
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.composer_label.label(), "nit");
    assert!(
        !rt.state.composer_body.text.contains(['\n', '\r']),
        "{:?}",
        rt.state.composer_body.text
    );
    assert!(rt.state.composer_body.text.starts_with("first line"));
}

#[test]
fn the_side_panel_opens_on_comments_before_ast_symbols() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    assert_eq!(state.inspector_tab, crate::InspectorTab::Comments);
    state.inspector_open = true;
    let rt = runtime(state, true);
    // The tab bar shows them in that order, `1` before `2`.
    assert!(rect_of_key(&rt, "tab-comments")[0] < rect_of_key(&rt, "tab-ast")[0]);
}

#[test]
fn digit_keys_pick_a_side_panel_tab_and_open_the_hidden_panel() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    rt.update(|s, _| s.focus = FocusPane::Diff);
    rt.frame(1.0 / 60.0);

    for (digit, tab) in [
        ("3", crate::InspectorTab::PrAndIssues),
        ("4", crate::InspectorTab::Assistant),
        ("2", crate::InspectorTab::AstSymbols),
        ("1", crate::InspectorTab::Comments),
    ] {
        rt.update(|s, _| s.inspector_open = false);
        window_key(&mut rt, Key::Text(digit.into()), plain());
        assert!(rt.state.inspector_open, "{digit} opens the side panel");
        assert_eq!(rt.state.inspector_tab, tab, "{digit}");
        // Picking a tab leaves the keyboard where it was, the AI tab's question box too.
        assert_eq!(rt.state.focused_pane(), FocusPane::Diff, "{digit}");
        assert!(!field_has_focus(&rt, crate::ASSISTANT_INPUT_KEY), "{digit}");
    }

    // Other digits are not tab keys.
    window_key(&mut rt, Key::Text("5".into()), plain());
    window_key(&mut rt, Key::Text("0".into()), plain());
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::Comments);

    // With the keyboard in the side panel, on the list of the AST Symbols tab, the panel
    // keeps it through a switch of tab and back.
    rt.update(|s, tx| {
        s.inspector_tab = crate::InspectorTab::AstSymbols;
        s.focus_pane(FocusPane::Inspector, tx);
    });
    settle_frames(&mut rt);
    window_key(&mut rt, Key::Text("1".into()), plain());
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::Comments);
    assert_eq!(rt.state.focused_pane(), FocusPane::Inspector);
    window_key(&mut rt, Key::Text("2".into()), plain());
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::AstSymbols);
    assert_eq!(rt.state.focused_pane(), FocusPane::Inspector);
}

#[test]
fn gt_and_g_shift_t_step_through_the_side_panel_tabs_and_wrap() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    rt.update(|s, _| {
        s.focus = FocusPane::Diff;
        s.inspector_open = false;
        s.inspector_tab = crate::InspectorTab::Comments;
    });
    rt.frame(1.0 / 60.0);
    let nav_mode = rt.state.nav_mode;
    let theme = rt.state.theme_spec.clone();

    // `g` says what may follow it, `t` and `T` among them.
    window_key(&mut rt, Key::Text("g".into()), plain());
    let hint = rt.state.status_message.clone().unwrap_or_default();
    assert!(hint.contains("t/T: side panel tab"), "{hint}");
    window_key(&mut rt, Key::Text("t".into()), plain());
    assert!(rt.state.inspector_open, "gt opens the side panel");
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::AstSymbols);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    assert_eq!(rt.state.nav_mode, nav_mode, "gt is not t");

    for tab in [
        crate::InspectorTab::PrAndIssues,
        crate::InspectorTab::Assistant,
        crate::InspectorTab::Comments,
    ] {
        window_key(&mut rt, Key::Text("g".into()), plain());
        window_key(&mut rt, Key::Text("t".into()), plain());
        assert_eq!(rt.state.inspector_tab, tab);
    }

    // `gT` goes back, wrapping from the first tab to the last, and opens a hidden panel.
    rt.update(|s, _| s.inspector_open = false);
    window_key(&mut rt, Key::Text("g".into()), plain());
    window_key(&mut rt, Key::Text("T".into()), shift());
    assert!(rt.state.inspector_open);
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::Assistant);
    assert_eq!(rt.state.theme_spec, theme, "gT is not T");
    for tab in [
        crate::InspectorTab::PrAndIssues,
        crate::InspectorTab::AstSymbols,
        crate::InspectorTab::Comments,
    ] {
        window_key(&mut rt, Key::Text("g".into()), plain());
        window_key(&mut rt, Key::Text("T".into()), shift());
        assert_eq!(rt.state.inspector_tab, tab);
    }

    // `]` still goes to the next tab, wrapping too.
    rt.update(|s, _| s.inspector_tab = crate::InspectorTab::Assistant);
    window_key(&mut rt, Key::Text("]".into()), plain());
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::Comments);
    window_key(&mut rt, Key::Text("]".into()), plain());
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::AstSymbols);

    // Alone, `t` cycles the navigator view and `T` the theme.
    window_key(&mut rt, Key::Text("t".into()), plain());
    assert_ne!(rt.state.nav_mode, nav_mode);
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::AstSymbols);
    window_key(&mut rt, Key::Text("T".into()), shift());
    assert_ne!(rt.state.theme_spec, theme);
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::AstSymbols);
}

#[test]
fn a_g_chord_ends_with_its_hint_and_does_not_outlive_a_dialog() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    rt.update(|s, _| {
        s.focus = FocusPane::Diff;
        s.inspector_open = true;
        s.inspector_tab = crate::InspectorTab::Comments;
    });
    rt.frame(1.0 / 60.0);

    // The hint the `g` put in the status bar goes when the chord is done.
    window_key(&mut rt, Key::Text("g".into()), plain());
    assert!(rt.state.status_message.is_some());
    window_key(&mut rt, Key::Text("t".into()), plain());
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::AstSymbols);
    assert_eq!(rt.state.status_message, None);

    // A `g` before Settings opens is forgotten: after it closes, `t` is the navigator view.
    let nav_mode = rt.state.nav_mode;
    window_key(&mut rt, Key::Text("g".into()), plain());
    window_key(&mut rt, Key::Text(",".into()), command());
    assert!(rt.state.settings.open);
    assert!(!rt.state.pending_g);
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.settings.open);
    window_key(&mut rt, Key::Text("t".into()), plain());
    assert_ne!(rt.state.nav_mode, nav_mode);
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::AstSymbols);
}

#[test]
fn one_is_actual_size_while_an_image_preview_shows_and_a_tab_otherwise() {
    let fx = create_preview_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file("assets/logo.png");
    assert!(state.preview.active, "images open as a preview");
    state.preview.wait_for_images();
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::Comments;
    state.focus = FocusPane::Diff;
    let mut rt = window_runtime(state);
    rt.frame(1.0 / 60.0);
    rt.frame(2.0 / 60.0);

    // The image is larger than the pane, so it opens fitted, and `1` shows it at 100%.
    assert!(!rt.state.preview.new_zoom.zoomed());
    window_key(&mut rt, Key::Text("1".into()), plain());
    assert!(rt.state.preview.new_zoom.zoomed(), "1 is actual size");
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::Comments);
    // The other digits still pick a tab.
    window_key(&mut rt, Key::Text("3".into()), plain());
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::PrAndIssues);

    // Without the preview, `1` is the first tab again.
    rt.update(|s, _| s.toggle_preview());
    settle_frames(&mut rt);
    assert!(!rt.state.picture_preview_showing());
    window_key(&mut rt, Key::Text("1".into()), plain());
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::Comments);
}

#[test]
fn side_panel_tab_keys_are_typed_while_a_text_field_has_the_keyboard() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    rt.update(|s, _| {
        s.inspector_open = false;
        s.inspector_tab = crate::InspectorTab::AstSymbols;
    });
    rt.frame(1.0 / 60.0);

    // The comment composer.
    window_key(&mut rt, Key::Text("c".into()), plain());
    assert!(rt.state.composer_open);
    assert!(field_has_focus(&rt, crate::COMPOSER_INPUT_KEY));
    for key in ["1", "2", "g", "t", "g", "T", "]", "4"] {
        window_key(&mut rt, Key::Text(key.into()), plain());
    }
    assert_eq!(rt.state.composer_body.text, "12gtgT]4");
    assert!(!rt.state.inspector_open);
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::AstSymbols);
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.composer_open);

    // The filter field of the AST Symbols tab.
    rt.update(|s, _| s.inspector_open = true);
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| tx.focus(crate::symbols_ui::SYMBOL_FILTER_INPUT_KEY, false));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.symbol_filter.focused);
    for key in ["2", "g", "t", "4"] {
        window_key(&mut rt, Key::Text(key.into()), plain());
    }
    assert_eq!(rt.state.symbol_filter.text, "2gt4");
    assert_eq!(rt.state.inspector_tab, crate::InspectorTab::AstSymbols);
    assert!(rt.state.symbol_filter.focused);
}

/// The fixture's window with `praise` saved as a custom label, saving to a scratch file.
fn runtime_with_saved_praise(fx: &Fixture, cfg_path: &Path) -> Runtime<AppState> {
    use glintdiff_core::comment_labels::{CustomLabel, LabelIcon};
    let mut config = glintdiff_core::config::AppConfig::default();
    config.comments.labels = LabelSet::with_custom([CustomLabel {
        name: "praise".to_string(),
        icon: LabelIcon::Star,
        blocking: false,
    }])
    .to_config();
    let mut state = app_without_cli_theme(fx, config);
    state.settings.config_path_override = Some(cfg_path.to_path_buf());
    window_runtime(state)
}

/// Opens Settings on the comment labels section through the sidebar.
fn open_comment_labels_section(rt: &mut Runtime<AppState>) {
    rt.update(|s, _| s.open_settings());
    settle(rt);
    click(rt, "settings-nav-comments");
    settle(rt);
    assert_eq!(
        rt.state.settings.section,
        crate::settings::SettingsSection::Comments
    );
}

fn custom_label_names(rt: &Runtime<AppState>) -> Vec<String> {
    glintdiff_core::comment_label_settings::rows(&rt.state.settings.draft.comments.labels)
        .into_iter()
        .skip(5)
        .map(|row| row.name)
        .collect()
}

#[test]
fn settings_list_the_built_in_labels_without_actions_and_refuse_to_change_them() {
    use glintdiff_core::comment_label_settings::LabelRowId;
    use glintdiff_core::comment_labels::SystemLabel;
    let fx = create_fixture();
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime_with_saved_praise(&fx, &dir.path().join("config.toml"));
    open_comment_labels_section(&mut rt);

    for label in SystemLabel::ALL {
        let key = format!("settings-label-{}", label.as_str());
        assert!(rt.find(&key).is_some(), "{key}");
        assert!(
            text_of_key(&rt, &format!("{key}-summary")).starts_with("built-in · "),
            "{key}"
        );
        for action in ["edit", "remove", "up", "down", "blocking"] {
            assert!(
                rt.find(&format!("{key}-{action}")).is_none(),
                "{key}-{action}"
            );
        }
    }
    assert_eq!(
        text_of_key(&rt, "settings-label-blocker-summary"),
        "built-in · blocks"
    );
    assert_eq!(text_of_key(&rt, "settings-label-entry-0-name"), "Praise");
    assert!(rt.find("settings-label-entry-0-remove").is_some());
    assert!(rt.find("settings-label-entry-0-edit").is_some());

    // Asked anyway, the form refuses and says so; the draft stays as saved.
    let saved = rt.state.settings.draft.comments.clone();
    let nit = LabelRowId::System(SystemLabel::Nit);
    rt.update(|s, _| s.remove_comment_label(nit));
    settle(&mut rt);
    assert_eq!(
        text_of_key(&rt, "settings-labels-notice"),
        "✗ Nit is a built-in label and cannot be removed."
    );
    rt.update(|s, _| s.edit_comment_label(nit));
    rt.update(|s, _| s.move_comment_label(nit, 1));
    rt.update(|s, _| s.set_comment_label_blocking(nit, true));
    settle(&mut rt);
    assert!(rt.state.settings.labels.draft.editing.is_none());
    assert_eq!(rt.state.settings.draft.comments, saved);
    assert!(!rt.state.settings.is_dirty());
}

#[test]
fn settings_add_move_and_remove_comment_labels_and_a_save_reaches_the_composer() {
    let fx = create_fixture();
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    let mut rt = runtime_with_saved_praise(&fx, &cfg_path);
    open_comment_labels_section(&mut rt);
    assert!(change_marks(&rt).contains(&"settings-labels-list-marked".to_string()));

    // A name the core rules refuse is said while it is typed, and Enter adds nothing.
    click_shown(&mut rt, crate::settings::labels::LABEL_NAME_INPUT_KEY);
    type_keys(&mut rt, "nit");
    assert_eq!(
        text_of_key(&rt, "settings-label-draft-message"),
        "nit is a built-in label: pick another name."
    );
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(custom_label_names(&rt), ["praise"]);

    // A valid one is added at the end; it blocks and has the flag icon.
    rt.update(|s, _| {
        s.settings.label_name = rune::TextEdit::new("security");
        s.comment_label_name_changed();
        s.settings.labels.draft.icon = glintdiff_core::comment_labels::LabelIcon::Flag;
        s.settings.labels.draft.blocking = true;
    });
    settle(&mut rt);
    click_shown(&mut rt, "settings-label-submit");
    assert_eq!(custom_label_names(&rt), ["praise", "security"]);
    assert_eq!(
        text_of_key(&rt, "settings-label-entry-1-summary"),
        "flag · blocks"
    );
    assert!(rt.state.settings.is_dirty());
    assert_eq!(text_of_key(&rt, "settings-save-label"), "Save (1)");

    // ↑ moves it above praise; the blocking switch of praise makes it block.
    click_shown(&mut rt, "settings-label-entry-1-up");
    assert_eq!(custom_label_names(&rt), ["security", "praise"]);
    click_shown(&mut rt, "settings-label-entry-1-blocking");
    assert_eq!(
        text_of_key(&rt, "settings-label-entry-1-summary"),
        "star · blocks"
    );

    // Add idea, then remove it again.
    click_shown(&mut rt, crate::settings::labels::LABEL_NAME_INPUT_KEY);
    for _ in 0..3 {
        window_key(&mut rt, Key::Backspace, plain());
    }
    type_keys(&mut rt, "idea");
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(custom_label_names(&rt), ["security", "praise", "idea"]);
    click_shown(&mut rt, "settings-label-entry-2-remove");
    assert_eq!(custom_label_names(&rt), ["security", "praise"]);

    // Save writes the list and the composer offers it at once, in that order.
    click_shown(&mut rt, "settings-save-btn");
    assert!(!rt.state.settings.open);
    let written = std::fs::read_to_string(&cfg_path).unwrap();
    let reloaded = glintdiff_core::config::AppConfig::load_from(&cfg_path).unwrap();
    assert_eq!(reloaded.comments, rt.state.app_config.comments, "{written}");
    assert!(rt.state.comment_labels.default_blocking("praise"));
    window_key(&mut rt, Key::Text("c".into()), plain());
    assert!(rt.state.composer_open);
    let names: Vec<String> = ["comment", "security", "praise"]
        .iter()
        .map(|l| text_of_key(&rt, &format!("{}-label", crate::views::composer_tag_key(l))))
        .collect();
    assert_eq!(names, ["Comment", "Security", "Praise"]);
}

#[test]
fn comment_label_changes_are_reverted_reset_and_dropped_by_cancel() {
    use glintdiff_core::comment_label_settings::LabelRowId;
    let fx = create_fixture();
    let dir = tempfile::tempdir().unwrap();
    let mut rt = runtime_with_saved_praise(&fx, &dir.path().join("config.toml"));
    open_comment_labels_section(&mut rt);
    let saved = rt.state.app_config.comments.clone();

    rt.update(|s, _| s.remove_comment_label(LabelRowId::Entry(0)));
    settle(&mut rt);
    assert!(rt.find("settings-labels-empty").is_some());
    click_shown(&mut rt, "settings-labels-list-revert");
    assert_eq!(rt.state.settings.draft.comments, saved);
    assert!(!rt.state.settings.is_dirty());

    click_shown(&mut rt, "settings-reset-section-btn");
    assert!(rt.state.settings.draft.comments.labels.is_empty());
    assert!(rt.state.settings.is_dirty());

    click_shown(&mut rt, "settings-cancel-btn");
    assert_eq!(rt.state.app_config.comments, saved);
    assert!(rt.state.comment_labels.contains("praise"));
}

#[test]
fn the_terminal_mouse_switch_is_marked_when_changed_and_found_by_search() {
    use glintdiff_core::config::AppConfig;

    let fx = create_fixture();
    let mut rt = runtime(app_without_cli_theme(&fx, AppConfig::default()), true);
    rt.update(|s, _| s.open_settings());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("settings-toggle-terminal-mouse").is_some());
    assert!(rt.find("settings-toggle-terminal-mouse-marked").is_none());

    // The switch, found by its accessible name, turns the setting off in the draft.
    let switch = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.label.as_deref() == Some("Mouse in the terminal app"))
        .expect("the Mouse switch is drawn");
    let [x, y, w, h] = switch.rect;
    rt.pointer_down(x + w / 2.0, y + h / 2.0);
    rt.pointer_up(x + w / 2.0, y + h / 2.0);
    rt.frame(2.0 / 60.0);
    assert!(!rt.state.settings.draft.ui.terminal_mouse);
    assert!(
        rt.state.app_config.ui.terminal_mouse,
        "nothing is saved yet"
    );
    assert!(rt.find("settings-toggle-terminal-mouse-marked").is_some());
    assert_eq!(
        text_of_key(&rt, "settings-toggle-terminal-mouse-state-text"),
        "✱ Unsaved · was On"
    );

    // Search finds it by the words a reader would try, and only it in its group.
    for (i, query) in ["mouse", "wheel", "terminal", "select text"]
        .into_iter()
        .enumerate()
    {
        rt.update(|s, _| s.settings.search_query.text = query.to_string());
        rt.frame((3 + i) as f64 / 60.0);
        assert!(
            rt.find("settings-toggle-terminal-mouse").is_some(),
            "{query:?} does not find the Mouse switch"
        );
        assert!(
            rt.find("settings-toggle-recent").is_none(),
            "{query:?} also finds Remember recent repositories"
        );
    }
    rt.update(|s, _| s.settings.search_query.text = "font size".to_string());
    rt.frame(8.0 / 60.0);
    assert!(rt.find("settings-toggle-terminal-mouse").is_none());
}

/// The canned threads, with GitHub letting the reviewer resolve the open ones and reopen the
/// resolved one.
fn github_threads_context_to_act_on(
    rt: &Runtime<AppState>,
) -> glintdiff_core::providers::ExternalReviewContext {
    let mut context = github_threads_context(rt);
    for thread in &mut context.pull_request.as_mut().unwrap().threads {
        thread.viewer_can_resolve = !thread.is_resolved;
        thread.viewer_can_unresolve = thread.is_resolved;
    }
    context
}

#[test]
fn a_github_thread_is_replied_to_resolved_and_reopened_only_after_a_confirmation() {
    use crate::thread_actions_ui::ThreadDialog;
    use glintdiff_core::thread_actions::{ThreadAction, ThreadOutcome};

    let fx = create_rows_fixture(0);
    let (mut rt, _ids) = comment_jump_runtime(&fx);
    let context = github_threads_context_to_act_on(&rt);
    rt.update(|s, _| {
        s.set_external(context.clone());
        s.inspector_open = true;
        s.inspector_tab = crate::InspectorTab::Comments;
        s.comment_filter = glintdiff_core::review_threads::CommentFilter::GitHub;
        s.comment_cursor = Some(CommentKey::GitHub("gh-800".into()));
    });
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    rest(&mut rt);
    assert!(rt.find("thread-reply-btn-gh-800").is_some());
    assert!(rt.find("thread-resolve-btn-gh-800").is_some());
    assert!(rt.find("thread-reopen-btn-gh-file").is_some());

    // `R` asks first, and `Esc` sends nothing.
    text_key(&mut rt, "R");
    let Some(ThreadDialog::Confirm { pending, .. }) = &rt.state.thread_dialog else {
        panic!("{:?}", rt.state.thread_dialog);
    };
    assert_eq!(pending.action, ThreadAction::Resolve);
    let said = text_of_key(&rt, "thread-confirm-sentence");
    assert!(said.contains(":800"), "{said}");
    assert!(said.contains("everyone on the pull request"), "{said}");
    press(&mut rt, Key::Escape, plain());
    assert!(rt.state.thread_dialog.is_none());
    assert!(rt.state.thread_actions.running().is_none());

    // `o` on an open thread is refused with GitHub's reason, and nothing opens.
    text_key(&mut rt, "o");
    assert!(rt.state.thread_dialog.is_none());
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("This thread is open already.")
    );

    // The card's button asks the same. Confirmed, it goes to the worker, which refuses it
    // here: the pull request was never synced into this repository's store, and nothing is
    // sent anywhere.
    click(&mut rt, "thread-resolve-btn-gh-800");
    settle_frames(&mut rt);
    assert!(
        matches!(rt.state.thread_dialog, Some(ThreadDialog::Confirm { .. })),
        "{:?} {:?} {:?}",
        rt.state.status_message,
        rt.find("thread-resolve-btn-gh-800"),
        rt.state.focused.as_ref().map(|f| f.stat.path.clone())
    );
    text_key(&mut rt, "y");
    settle_frames(&mut rt);
    assert!(rt.state.thread_dialog.is_none());
    assert!(rt.state.thread_actions.running().is_none());
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.starts_with("The thread was not resolved"), "{said}");

    // `c` writes a reply; the confirmation shows it, `Back` returns to it.
    text_key(&mut rt, "c");
    assert!(matches!(
        rt.state.thread_dialog,
        Some(ThreadDialog::Reply { .. })
    ));
    rt.update(|s, _| {
        s.thread_reply.insert("Fixed in the next commit.");
        s.submit_thread_reply();
    });
    rest(&mut rt);
    assert_eq!(
        text_of_key(&rt, "thread-confirm-reply"),
        "Fixed in the next commit."
    );
    click(&mut rt, "thread-dialog-back");
    settle_frames(&mut rt);
    assert!(matches!(
        rt.state.thread_dialog,
        Some(ThreadDialog::Reply { .. })
    ));
    assert_eq!(rt.state.thread_reply.text, "Fixed in the next commit.");

    // Sent, and not taken: the text is kept for the next reply to the thread.
    rt.update(|s, _| s.submit_thread_reply());
    rest(&mut rt);
    click(&mut rt, "thread-action-confirm");
    settle_frames(&mut rt);
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(
        said.starts_with("The reply was not sent (it is kept)"),
        "{said}"
    );
    rt.update(|s, _| s.open_thread_reply("gh-800"));
    assert_eq!(rt.state.thread_reply.text, "Fixed in the next commit.");
    press(&mut rt, Key::Escape, plain());
    assert!(rt.state.thread_dialog.is_none());

    // GitHub took a resolve: the pull request read again shows it.
    let mut after = context.clone();
    after.pull_request.as_mut().unwrap().threads[0].is_resolved = true;
    rt.update(|s, _| {
        let thread = s.pr_thread("gh-800").unwrap().clone();
        let pending = s
            .thread_actions
            .ask(&thread, ThreadAction::Resolve)
            .unwrap();
        s.thread_actions.start(pending);
    });
    settle_frames(&mut rt);
    assert!(rt.find("thread-sending-gh-800").is_some());
    // One at a time.
    text_key(&mut rt, "c");
    assert!(rt.state.thread_dialog.is_none());
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(glintdiff_core::thread_actions::RUNNING_MESSAGE)
    );
    rt.update(|s, _| {
        s.apply_worker_resp(crate::worker::WorkerResp::ThreadActed {
            thread_id: "gh-800".into(),
            action: ThreadAction::Resolve,
            outcome: ThreadOutcome::Done(Box::new(glintdiff_core::providers::SyncReport {
                context: after,
                warnings: Vec::new(),
            })),
        })
    });
    settle_frames(&mut rt);
    assert!(rt.state.pr_thread("gh-800").unwrap().is_resolved);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Resolved on GitHub.")
    );
    assert!(rt.find("thread-reopen-btn-gh-800").is_some());
}

/// Opens the reply dialog of thread `gh-800` with `body` typed.
fn thread_reply_runtime(fx: &Fixture, body: &str) -> Runtime<AppState> {
    let (mut rt, _ids) = comment_jump_runtime(fx);
    let context = github_threads_context_to_act_on(&rt);
    rt.update(|s, _| {
        s.set_external(context);
        s.open_thread_reply("gh-800");
        s.thread_reply.insert(body);
    });
    rest(&mut rt);
    rt
}

#[test]
fn a_second_press_on_review_reply_does_not_send_the_reply() {
    use crate::thread_actions_ui::{Step, ThreadDialog};

    let fx = create_rows_fixture(0);
    let mut rt = thread_reply_runtime(&fx, "Fixed.");
    // Both presses of a double click land before a frame shows the confirmation: the second
    // is a press on "Review reply…", not on the button the confirmation puts in its place.
    rt.update(|s, _| {
        s.press_step(Step::Next);
        s.press_step(Step::Next);
        // Nor does a press meant for the confirmation send what no frame has shown yet.
        s.press_step(Step::Send);
        s.confirm_thread_action();
    });
    assert!(rt.state.thread_actions.running().is_none());
    assert!(matches!(
        rt.state.thread_dialog,
        Some(ThreadDialog::Confirm { .. })
    ));
    // The confirmation asks for the keyboard: it has no field of its own.
    assert_eq!(
        rt.state.pending_focus,
        Some(crate::thread_actions_ui::THREAD_CONFIRM_KEY)
    );
    // Shown, it sends on the press meant for it.
    rest(&mut rt);
    rt.update(|s, _| s.press_step(Step::Next));
    assert!(rt.state.thread_actions.running().is_none());
    rt.update(|s, _| s.press_step(Step::Send));
    // The worker answers at once here, and refuses: this pull request was never synced.
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.starts_with("The reply was not sent"), "{said}");
    // And not a second one while one is on its way.
    rt.update(|s, _| {
        s.thread_actions
            .start(glintdiff_core::thread_actions::PendingThreadAction {
                thread_id: "gh-800".into(),
                action: glintdiff_core::thread_actions::ThreadAction::Reopen,
            });
        s.thread_dialog = Some(ThreadDialog::confirm(
            glintdiff_core::thread_actions::PendingThreadAction {
                thread_id: "gh-800".into(),
                action: glintdiff_core::thread_actions::ThreadAction::Resolve,
            },
        ));
    });
    rt.frame(1.0);
    rt.update(|s, _| s.confirm_thread_action());
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(glintdiff_core::thread_actions::RUNNING_MESSAGE)
    );
}

#[test]
fn a_thread_dialog_closes_when_its_thread_leaves_and_keeps_the_reply() {
    let fx = create_rows_fixture(0);
    let mut rt = thread_reply_runtime(&fx, "Half a reply");
    assert!(
        rt.state
            .unsaved_drafts()
            .contains(&"The reply to a GitHub thread you are writing")
    );
    let mut gone = github_threads_context_to_act_on(&rt);
    gone.pull_request
        .as_mut()
        .unwrap()
        .threads
        .retain(|t| t.id != "gh-800");
    rt.update(|s, _| s.set_external(gone));
    rest(&mut rt);
    assert!(rt.state.thread_dialog.is_none());
    assert!(
        rt.find(crate::thread_actions_ui::THREAD_REPLY_INPUT_KEY)
            .is_none()
    );
    assert_eq!(rt.state.thread_reply.text, "");
    assert!(
        rt.state.unsaved_drafts().is_empty(),
        "{:?}",
        rt.state.unsaved_drafts()
    );
    // The thread comes back: so does the reply.
    let back = github_threads_context_to_act_on(&rt);
    rt.update(|s, _| {
        s.set_external(back);
        s.open_thread_reply("gh-800");
    });
    assert_eq!(rt.state.thread_reply.text, "Half a reply");
}

#[test]
fn a_stopped_worker_ends_the_thread_action_on_its_way() {
    use crate::thread_actions_ui::Step;

    let fx = create_rows_fixture(0);
    let mut rt = thread_reply_runtime(&fx, "Sent into the void");
    rt.update(|s, _| s.press_step(Step::Next));
    rest(&mut rt);
    rt.update(|s, _| {
        // Held back, so the worker does not answer before it stops.
        let pending = match &s.thread_dialog {
            Some(crate::thread_actions_ui::ThreadDialog::Confirm { pending, .. }) => {
                pending.clone()
            }
            other => panic!("{other:?}"),
        };
        s.thread_dialog = None;
        s.thread_actions.start(pending);
        s.worker_stopped(None);
    });
    assert!(rt.state.thread_actions.running().is_none());
    // The reply was not sent: it is kept.
    rt.update(|s, _| s.open_thread_reply("gh-800"));
    assert_eq!(rt.state.thread_reply.text, "Sent into the void");
}

#[test]
fn another_branch_checked_out_under_the_app_closes_the_thread_dialog() {
    let fx = create_rows_fixture(0);
    let mut rt = thread_reply_runtime(&fx, "About the old branch");
    let repo = fx._dir.path().join("repo");
    let out = Command::new("git")
        .args(["checkout", "-q", "-b", "feat/other"])
        .current_dir(&repo)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let before = rt.state.workspace.as_ref().unwrap().session.id;
    rt.update(|s, _| s.reload_repo());
    settle_frames(&mut rt);
    assert_ne!(rt.state.workspace.as_ref().unwrap().session.id, before);
    assert!(rt.state.thread_dialog.is_none());
    assert_eq!(rt.state.thread_reply.text, "");
    rt.update(|s, _| s.open_thread_reply("gh-800"));
    assert_eq!(
        rt.state.thread_reply.text, "",
        "a reply of the review left behind"
    );
}

#[test]
fn a_published_comment_is_replied_to_and_resolved_on_github_in_its_thread() {
    use crate::thread_actions_ui::ThreadDialog;
    use glintdiff_core::providers::{PrReviewThread, PrThreadComment};
    use glintdiff_core::thread_actions::ThreadAction;

    let fx = create_rows_fixture(0);
    let (mut rt, ids) = comment_jump_runtime(&fx);
    let id = ids.long_800;
    {
        let ws = rt.state.workspace.as_ref().unwrap();
        let comment = ws
            .store
            .list_comments(ws.session.id, None)
            .unwrap()
            .into_iter()
            .find(|c| c.id == id)
            .unwrap();
        ws.store
            .mark_comments_published(
                &[(&comment).into()],
                "https://github.com/acme/platform/pull/7#pullrequestreview-55",
            )
            .unwrap();
    }
    rt.update(|s, _| s.refresh_entries());
    settle_frames(&mut rt);
    let mut context = github_threads_context(&rt);
    let written = {
        let c = rt.state.all_comments.iter().find(|c| c.id == id).unwrap();
        assert!(c.github_comment_id.is_some());
        rt.state
            .comment_labels
            .written(&c.label, c.blocking, &c.body)
    };
    let copy = PrReviewThread {
        id: "gh-copy".into(),
        path: LONG.into(),
        line: Some(800),
        original_line: Some(800),
        side: DiffSide::New,
        viewer_can_resolve: true,
        comments: vec![PrThreadComment {
            id: "gh-copy-1".into(),
            author: "me".into(),
            body: written,
            created_at: chrono::Utc::now(),
            url: Some("https://github.com/acme/platform/pull/7#discussion_r800".into()),
            review_id: Some(55),
        }],
        ..Default::default()
    };
    // Before a sync has read its thread, a reply says to sync first.
    rt.update(|s, _| {
        s.inspector_open = true;
        s.inspector_tab = crate::InspectorTab::Comments;
        s.comment_filter = glintdiff_core::review_threads::CommentFilter::Mine;
        s.comment_cursor = Some(CommentKey::Local(id));
    });
    rt.update(|s, tx| s.focus_pane(FocusPane::Inspector, tx));
    rest(&mut rt);
    text_key(&mut rt, "c");
    assert!(rt.state.thread_dialog.is_none());
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(glintdiff_core::review_threads::PUBLISHED_NOT_SYNCED_MESSAGE)
    );

    // Read: its copy is not shown as a thread of its own, and its card replies there.
    // Stored as a sync leaves it, so the reload after a resolve reads it back.
    context.pull_request.as_mut().unwrap().threads.push(copy);
    {
        let ws = rt.state.workspace.as_ref().unwrap();
        ws.store
            .upsert_pr_cache(ws.session.id, context.pull_request.as_ref().unwrap())
            .unwrap();
    }
    rt.update(|s, _| s.set_external(context));
    rest(&mut rt);
    assert!(rt.find("thread-card-gh-copy").is_none());
    text_key(&mut rt, "c");
    assert!(
        matches!(&rt.state.thread_dialog, Some(ThreadDialog::Reply { thread_id }) if thread_id == "gh-copy"),
        "{:?} {:?}",
        rt.state.thread_dialog,
        rt.state.status_message
    );
    press(&mut rt, Key::Escape, plain());
    assert!(rt.state.thread_dialog.is_none());
    // The card's button does the same; the cursor moving onto the card shows it.
    text_key(&mut rt, "k");
    text_key(&mut rt, "j");
    rest(&mut rt);
    assert_eq!(rt.state.comment_cursor, Some(CommentKey::Local(id)));
    click(&mut rt, &format!("published-reply-btn-{id}"));
    settle_frames(&mut rt);
    assert!(matches!(
        &rt.state.thread_dialog,
        Some(ThreadDialog::Reply { thread_id }) if thread_id == "gh-copy"
    ));
    press(&mut rt, Key::Escape, plain());

    // `R` resolves it here and asks to resolve its thread on GitHub too.
    text_key(&mut rt, "R");
    settle_frames(&mut rt);
    let Some(ThreadDialog::Confirm { pending, .. }) = &rt.state.thread_dialog else {
        panic!("{:?} {:?}", rt.state.thread_dialog, rt.state.status_message);
    };
    assert_eq!(pending.thread_id, "gh-copy");
    assert_eq!(pending.action, ThreadAction::Resolve);
    assert_eq!(
        rt.state
            .all_comments
            .iter()
            .find(|c| c.id == id)
            .unwrap()
            .state,
        glintdiff_core::store::CommentState::Resolved
    );
    press(&mut rt, Key::Escape, plain());
    assert!(rt.state.thread_actions.running().is_none());
}

// ----- The Review Queue on Home ---------------------------------------------------------------

mod review_queue {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    use chrono::{DateTime, Utc};
    use glintdiff_core::error::Result;
    use glintdiff_core::pull_request::OpenedPullRequest;
    use glintdiff_core::review_queue::provider::{
        QueueEnrichment, QueueListing, QueueSearch, ReviewQueueProvider,
    };
    use glintdiff_core::review_queue::query::ViewQuery;
    use glintdiff_core::review_queue::run::QueueEvent;
    use glintdiff_core::review_queue::sample::sample_clock;
    use glintdiff_core::review_queue::{
        Involvement, Known, QueueAuthor, QueueItem, QueueItemKey, ReviewQueue, SnoozeUntil,
    };
    use rune::Key;

    use super::*;
    use crate::pull_request_ui::OPEN_PR_CHOOSE_FOLDER_KEY;
    use crate::review_queue_ui::{
        QUEUE_FILTER_ERROR_KEY, QUEUE_OFF_KEY, QUEUE_SECTION_KEY, QUEUE_SNOOZE_CHANGED_KEY,
        QUEUE_SNOOZE_KEY, QUEUE_TURN_ON_KEY, QueueProviders, queue_row_key, queue_row_snooze_key,
        queue_suggestion_key,
    };
    use crate::start_ui::StartRow;

    fn item(repo: &str, number: u64, title: &str) -> QueueItem {
        let at = glintdiff_core::comment_time::sample_written_at();
        QueueItem {
            key: QueueItemKey {
                host: "github.com".to_string(),
                repo_path: repo.to_string(),
                number,
            },
            node_id: format!("PR_{repo}_{number}"),
            url: format!("https://github.com/{repo}/pull/{number}"),
            title: title.to_string(),
            author: QueueAuthor {
                login: "maria".to_string(),
                is_bot: false,
            },
            is_draft: false,
            created_at: at,
            updated_at: at + chrono::Duration::minutes(i64::try_from(number % 1000).unwrap()),
            base_ref: "main".to_string(),
            head_oid: format!("head{number}"),
            labels: Vec::new(),
            assignees: Vec::new(),
            size: None,
            review_decision: None,
            requested: Vec::new(),
            involvement: Involvement {
                review_requested: true,
                reviewed: false,
            },
            my_review: None,
            threads: Known::Unknown,
            ci: Known::Unknown,
        }
    }

    /// A provider that lists fixed rows and records what it was asked.
    struct Fake {
        requested: Vec<QueueItem>,
        custom: Vec<QueueItem>,
        calls: Arc<Mutex<Vec<String>>>,
        /// Holds `list` until the test opens it.
        gate: Option<Arc<(Mutex<bool>, Condvar)>>,
        /// Added to the record of each `detail`: which settings built the provider.
        tag: Option<String>,
    }

    impl ReviewQueueProvider for Fake {
        fn provider_name(&self) -> &'static str {
            "fake"
        }

        fn host(&self) -> &str {
            "github.com"
        }

        fn viewer(&self) -> Result<String> {
            self.calls.lock().unwrap().push("viewer".to_string());
            Ok("niklas".to_string())
        }

        fn list(&self, search: &QueueSearch, _: usize) -> Result<QueueListing> {
            if let Some(gate) = &self.gate {
                let (open, wake) = &**gate;
                let mut open = open.lock().unwrap();
                while !*open {
                    open = wake.wait(open).unwrap();
                }
            }
            let (name, items) = match search {
                QueueSearch::ReviewRequested => ("list:requested", self.requested.clone()),
                QueueSearch::Reviewed => ("list:reviewed", Vec::new()),
                QueueSearch::Custom(_) => ("list:custom", self.custom.clone()),
            };
            self.calls.lock().unwrap().push(name.to_string());
            Ok(QueueListing {
                items,
                truncated: false,
            })
        }

        fn enrich(&self, _: &[String]) -> Result<Vec<(String, QueueEnrichment)>> {
            self.calls.lock().unwrap().push("enrich".to_string());
            Ok(Vec::new())
        }

        fn detail(
            &self,
            key: &QueueItemKey,
            _: &str,
        ) -> Result<glintdiff_core::review_queue::detail::PullRequestDetail> {
            let call = match &self.tag {
                Some(tag) => format!("detail:{}:{tag}", key.number),
                None => format!("detail:{}", key.number),
            };
            self.calls.lock().unwrap().push(call);
            // Built with no token (`""`) or out of reach (`"offline"`): the host will not answer.
            let refused = match self.tag.as_deref() {
                Some("") => {
                    Some(glintdiff_core::providers::error::ProviderErrorKind::Unauthenticated)
                }
                Some("offline") => {
                    Some(glintdiff_core::providers::error::ProviderErrorKind::Unreachable)
                }
                _ => None,
            };
            if let Some(kind) = refused {
                use glintdiff_core::providers::error::ProviderError;
                return Err(glintdiff_core::error::CoreError::ProviderRequest(
                    ProviderError {
                        provider: "github".to_string(),
                        host: Some("github.com".to_string()),
                        kind,
                        retry_at: None,
                        message: "The host will not answer.".to_string(),
                    },
                ));
            }
            // The providers of the details are built apart from a run's, so their rows carry
            // another number: the pull request is the one asked about.
            let mut asked = item(&key.repo_path, key.number, "Read from its host");
            if let Some(listed) = self
                .requested
                .iter()
                .chain(&self.custom)
                .find(|i| i.key == *key)
            {
                asked = listed.clone();
            }
            Ok(glintdiff_core::review_queue::sample::sample_detail(&asked))
        }
    }

    /// Providers that list `requested` (with the number of the run added to each number)
    /// and record the calls of every run in `calls`.
    fn fake_providers(
        requested: Vec<QueueItem>,
        custom: Vec<QueueItem>,
        calls: Arc<Mutex<Vec<String>>>,
        gate: Option<Arc<(Mutex<bool>, Condvar)>>,
        runs: Arc<AtomicUsize>,
    ) -> QueueProviders {
        Arc::new(move |_| {
            let generation = runs.fetch_add(1, Ordering::SeqCst) as u64;
            let requested = requested
                .iter()
                .cloned()
                .map(|mut item| {
                    item.key.number += generation * 100;
                    item.node_id = format!("{}_{generation}", item.node_id);
                    item
                })
                .collect();
            vec![(
                "github.com".to_string(),
                Ok(Box::new(Fake {
                    requested,
                    custom: custom.clone(),
                    calls: Arc::clone(&calls),
                    gate: gate.clone(),
                    tag: None,
                }) as Box<dyn ReviewQueueProvider>),
            )]
        })
    }

    fn numbers(state: &AppState) -> Vec<u64> {
        state
            .queue
            .rows()
            .iter()
            .map(|shown| shown.row.item.key.number)
            .collect()
    }

    fn take_calls(calls: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        std::mem::take(&mut *calls.lock().unwrap())
    }

    /// Fills `queue` with `items` as the involvement listing of a run that finished at `now`.
    fn fill(queue: &mut ReviewQueue, items: Vec<QueueItem>, now: DateTime<Utc>) {
        let view = ViewQuery::parse("review-requested:@me").unwrap();
        let request = queue
            .refresh_request(&view, now, std::time::Duration::from_secs(60), true)
            .unwrap();
        for event in [
            QueueEvent::Hosts {
                hosts: vec!["github.com".to_string()],
            },
            QueueEvent::Listed {
                host: "github.com".to_string(),
                login: "niklas".to_string(),
                search: None,
                items,
                truncated: false,
            },
            QueueEvent::Finished,
        ] {
            queue.apply(request.seq, event, now);
        }
    }

    #[test]
    fn home_with_the_queue_off_asks_nothing_until_it_is_turned_on() {
        let home = tempfile::tempdir().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let runs = Arc::new(AtomicUsize::new(0));
        let providers = fake_providers(
            vec![item("acme/app", 1, "Fix token refresh race")],
            Vec::new(),
            Arc::clone(&calls),
            None,
            Arc::clone(&runs),
        );
        let state = start_page_app(home.path()).with_review_queue_providers(providers);
        let mut rt = polled_window(state);

        // Off: the card, no section, no run, nothing asked.
        assert!(!rt.state.review_queue_enabled());
        assert!(rt.find(QUEUE_OFF_KEY).is_some());
        assert!(rt.find(QUEUE_SECTION_KEY).is_none());
        assert_eq!(rt.state.queue.runs_started, 0);
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        assert!(take_calls(&calls).is_empty());
        assert!(
            !rt.state
                .start_rows()
                .iter()
                .any(|row| matches!(row, StartRow::Queue(_)))
        );

        // Turn on: the setting is saved and the queue is asked for. A font zoomed for this
        // session only is not saved with it, and stays zoomed.
        rt.update(|s, _| s.zoom_code_font(Some(4)));
        let zoomed = rt.state.app_config.ui.fonts.clone();
        assert_ne!(zoomed, glintdiff_core::config::FontConfig::default());
        click(&mut rt, QUEUE_TURN_ON_KEY);
        frames(&mut rt);
        assert!(rt.state.review_queue_enabled());
        let file = scratch_home_paths(home.path())
            .file()
            .unwrap()
            .to_path_buf();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("[review_queue]"), "{saved}");
        assert!(saved.contains("enabled = true"), "{saved}");
        let on_disk = glintdiff_core::config::AppConfig::load_from(&file).unwrap();
        assert_eq!(
            on_disk.ui.fonts,
            glintdiff_core::config::FontConfig::default()
        );
        assert_eq!(rt.state.app_config.ui.fonts, zoomed);
        assert_eq!(rt.state.queue.runs_started, 1);
        assert_eq!(numbers(&rt.state), [1]);
        assert!(rt.find(QUEUE_SECTION_KEY).is_some());
        assert!(rt.find(QUEUE_OFF_KEY).is_none());
        assert!(
            rt.find(&queue_row_key(&rt.state.queue.rows()[0].row.item.key))
                .is_some()
        );
        let asked = take_calls(&calls);
        assert!(asked.contains(&"list:requested".to_string()), "{asked:?}");

        // Shown again while it is fresh: nothing more is asked.
        rt.update(|s, _| s.show_start_page());
        assert_eq!(rt.state.queue.runs_started, 1);
    }

    #[test]
    fn switching_views_asks_only_for_what_the_view_needs() {
        let home = tempfile::tempdir().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let runs = Arc::new(AtomicUsize::new(0));
        let providers = fake_providers(
            vec![item("acme/app", 1, "Fix token refresh race")],
            vec![{
                let mut mine = item("acme/app", 2, "My own change");
                mine.author.login = "niklas".to_string();
                mine.involvement.review_requested = false;
                mine
            }],
            Arc::clone(&calls),
            None,
            Arc::clone(&runs),
        );
        let mut state = start_page_app(home.path());
        state.app_config.review_queue.enabled = true;
        let mut state = state.with_review_queue_providers(providers);
        assert_eq!(state.queue.runs_started, 1);
        let first = take_calls(&calls);
        assert!(first.contains(&"list:requested".to_string()), "{first:?}");
        assert!(first.contains(&"list:reviewed".to_string()), "{first:?}");
        assert!(!first.contains(&"list:custom".to_string()), "{first:?}");

        let index_of = |state: &AppState, name: &str| {
            state
                .queue
                .views()
                .iter()
                .position(|(view, _)| view.name == name)
                .unwrap()
        };
        // Another view of the involvement listing: fresh, nothing is asked.
        let re_review = index_of(&state, "Re-review");
        state.select_review_queue_view(re_review);
        assert_eq!(state.queue.runs_started, 1);
        assert!(take_calls(&calls).is_empty());

        // A custom search: only its own listing is asked for.
        let mine = index_of(&state, "Mine");
        state.select_review_queue_view(mine);
        assert_eq!(state.queue.runs_started, 2);
        let asked = take_calls(&calls);
        assert!(asked.contains(&"list:custom".to_string()), "{asked:?}");
        assert!(!asked.contains(&"list:requested".to_string()), "{asked:?}");
        assert!(!asked.contains(&"list:reviewed".to_string()), "{asked:?}");
        assert_eq!(numbers(&state), [2]);

        // `[` goes back to Re-review, and `]` forward again, without asking.
        state.step_review_queue_view(false);
        assert_eq!(state.queue.view_index(), mine - 1);
        state.step_review_queue_view(true);
        assert_eq!(state.queue.view_index(), mine);
        assert_eq!(state.queue.runs_started, 2);
    }

    #[test]
    fn a_forced_refresh_drops_the_run_before_it_and_its_events() {
        let home = tempfile::tempdir().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let runs = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let providers = fake_providers(
            vec![item("acme/app", 1, "Fix token refresh race")],
            Vec::new(),
            Arc::clone(&calls),
            Some(Arc::clone(&gate)),
            Arc::clone(&runs),
        );
        let mut state = start_page_app(home.path());
        state.app_config.review_queue.enabled = true;
        state.background.set_wait(false);
        let state = state.with_review_queue_providers(providers);
        let mut rt = polled_window(state);

        // The first run waits at the host.
        assert!(rt.state.queue.is_running());
        let first_seq = rt.state.queue_run_seq().unwrap();
        let started = std::time::Instant::now();
        while runs.load(Ordering::SeqCst) < 1 {
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            std::thread::yield_now();
        }

        // `r` forces a new run; the old one is dropped.
        window_key(&mut rt, Key::Text("r".into()), plain());
        assert_eq!(rt.state.queue.runs_started, 2);
        let second_seq = rt.state.queue_run_seq().unwrap();
        assert_ne!(first_seq, second_seq);
        while runs.load(Ordering::SeqCst) < 2 {
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            std::thread::yield_now();
        }

        // Both runs may go on now: only the second one's rows arrive.
        {
            let (open, wake) = &*gate;
            *open.lock().unwrap() = true;
            wake.notify_all();
        }
        while rt.state.queue.is_running() {
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            std::thread::sleep(std::time::Duration::from_millis(5));
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(numbers(&rt.state), [101]);

        // A late event of the dropped run changes nothing.
        let before = rt.state.queue.rows().to_vec();
        rt.update(|s, _| {
            let changed = s.apply_queue_events(
                first_seq,
                vec![QueueEvent::Listed {
                    host: "github.com".to_string(),
                    login: "niklas".to_string(),
                    search: None,
                    items: vec![item("acme/app", 999, "From the dropped run")],
                    truncated: false,
                }],
            );
            assert!(!changed);
        });
        assert_eq!(rt.state.queue.rows(), before.as_slice());
    }

    #[test]
    fn leaving_home_stops_the_run_on_its_way() {
        let home = tempfile::tempdir().unwrap();
        let repos = tempfile::tempdir().unwrap();
        let app = scratch_repository(
            repos.path(),
            "example-app",
            "feature/proj-128-csv-export",
            APP_FILE,
            None,
        );
        let calls = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let providers = fake_providers(
            vec![item("acme/app", 1, "Fix token refresh race")],
            Vec::new(),
            calls,
            Some(Arc::clone(&gate)),
            Arc::new(AtomicUsize::new(0)),
        );
        let mut state = window_app(home.path(), &app);
        state.app_config.review_queue.enabled = true;
        state.background.set_wait(false);
        let mut state = state.with_review_queue_providers(providers);
        state.settle();
        let mut rt = polled_window(state);
        // Not on Home: nothing is asked.
        assert_eq!(rt.state.queue.runs_started, 0);

        rt.update(|s, _| s.toggle_start_page());
        frames(&mut rt);
        assert!(rt.state.queue.is_running());
        rt.update(|s, _| s.close_start_page());
        frames(&mut rt);
        assert!(!rt.state.queue.is_running());
        let view = rt.state.queue.views()[0].1.clone();
        assert!(
            rt.state
                .queue
                .queue
                .accounts(&view)
                .iter()
                .all(|account| !account.refreshing)
        );
        let (open, wake) = &*gate;
        *open.lock().unwrap() = true;
        wake.notify_all();
    }

    #[test]
    fn a_filter_that_does_not_parse_says_why_and_keeps_the_rows() {
        let mut state = AppState::from_config(create_fixture().config, false);
        state.start_page_scene(false);
        let now = state.clock.now();
        state.review_queue_scene(true, |queue| {
            fill(
                queue,
                vec![
                    item("acme/app", 1, "Fix token refresh race"),
                    item("acme/infra", 2, "Bump base image"),
                ],
                now,
            );
        });
        assert_eq!(numbers(&state).len(), 2);

        state.set_review_queue_filter("infra");
        assert_eq!(numbers(&state), [2]);
        assert_eq!(state.queue.filter_error, None);

        state.set_review_queue_filter("infra frobnicate:yes");
        let error = state.queue.filter_error.clone().expect("a parse error");
        assert!(error.contains("frobnicate"), "{error}");
        // The rows keep the last filter that parsed.
        assert_eq!(numbers(&state), [2]);
        let rt = runtime(state, true);
        assert_eq!(text_of_key(&rt, QUEUE_FILTER_ERROR_KEY), error);
        let mut state = rt.state;

        state.set_review_queue_filter("");
        assert_eq!(numbers(&state).len(), 2);
        assert_eq!(state.queue.filter_error, None);
    }

    #[test]
    fn with_five_hundred_rows_only_the_rows_in_view_are_built() {
        let mut state = AppState::from_config(create_fixture().config, false);
        state.start_page_scene(false);
        let now = state.clock.now();
        let items: Vec<QueueItem> = (1..=500)
            .map(|number| item("acme/app", number, &format!("Change {number}")))
            .collect();
        state.review_queue_scene(true, |queue| fill(queue, items, now));
        assert_eq!(state.queue.rows().len(), 500);
        let keys: Vec<String> = state
            .queue
            .rows()
            .iter()
            .map(|shown| queue_row_key(&shown.row.item.key))
            .collect();
        let rt = runtime(state, true);
        let built = keys.iter().filter(|key| rt.find(key).is_some()).count();
        assert!(built > 0, "no row is built");
        assert!(built <= 20, "{built} of 500 rows are built");
    }

    #[test]
    fn a_row_opens_in_the_clone_that_has_it_and_home_closes_onto_the_diff() {
        let home = tempfile::tempdir().unwrap();
        let repos = tempfile::tempdir().unwrap();
        let platform = scratch_repository(
            repos.path(),
            "platform",
            "feature/proj-12-first",
            PLATFORM_FILE,
            Some("https://github.com/acme/platform.git"),
        );
        let list_file = scratch_home_paths(home.path())
            .recent_file()
            .unwrap()
            .to_path_buf();
        glintdiff_core::recent::RecentRepositories::record(&list_file, &platform, Utc::now())
            .unwrap();

        let mut state = start_page_app(home.path());
        state.open_pr.starter = offline_opening;
        let now = state.clock.now();
        state.review_queue_scene(true, |queue| {
            fill(
                queue,
                vec![
                    item("acme/platform", 12, "First change"),
                    item("acme/elsewhere", 7, "Not cloned here"),
                ],
                now,
            );
        });
        let first = state
            .queue
            .rows()
            .iter()
            .position(|shown| shown.row.item.key.number == 12)
            .unwrap();
        state.set_start_cursor(StartRow::Queue(first));
        let mut rt = polled_window(state);

        window_key(&mut rt, Key::Enter, plain());
        assert_eq!(open_repository_path(&rt.state), Some(canonical(&platform)));
        assert_eq!(
            openings().last().cloned(),
            Some((
                platform.clone(),
                "https://github.com/acme/platform/pull/12".to_string()
            ))
        );
        assert!(!rt.state.shows_start_page(), "Home closed onto the review");
        await_opening(&mut rt);
        rt.update(|s, _| s.close_open_pull_request());

        // A row no known clone has: the prompt offers to choose its folder.
        rt.update(|s, _| s.toggle_start_page());
        frames(&mut rt);
        let key = rt
            .state
            .queue
            .rows()
            .iter()
            .find(|shown| shown.row.item.key.number == 7)
            .unwrap()
            .row
            .item
            .key
            .clone();
        click(&mut rt, &queue_row_key(&key));
        frames(&mut rt);
        assert!(rt.state.open_pr.open);
        assert!(rt.state.open_pr.unmatched.is_some());
        assert!(rt.find(OPEN_PR_CHOOSE_FOLDER_KEY).is_some());
    }

    #[test]
    fn the_open_pull_request_prompt_suggests_rows_of_the_first_view() {
        let mut state = AppState::from_config(create_fixture().config, false);
        state.start_page_scene(false);
        let now = state.clock.now();
        state.review_queue_scene(true, |queue| {
            fill(
                queue,
                vec![
                    item("acme/app", 1, "Fix token refresh race"),
                    item("acme/infra", 2, "Bump base image"),
                ],
                now,
            );
        });
        let mut rt = polled_window(state);
        window_key(&mut rt, Key::Text("#".into()), plain());
        assert!(rt.state.open_pr.open);
        assert_eq!(rt.state.queue.suggestions().len(), 2);
        assert!(rt.find(&queue_suggestion_key(0)).is_some());

        // Typing filters the suggestions with the queue's own words.
        rt.update(|s, _| s.open_pr.input = rune::TextEdit::new("infra".to_string()));
        frames(&mut rt);
        assert_eq!(rt.state.queue.suggestions().len(), 1);
        assert_eq!(rt.state.queue.suggestions()[0].row.item.key.number, 2);

        // `↓` chooses it; an edit of what is typed lets go of it again.
        window_key(&mut rt, Key::Down, plain());
        assert_eq!(rt.state.open_pr.suggestion, Some(0));
        click_shown(&mut rt, crate::pull_request_ui::OPEN_PR_INPUT_KEY);
        // A space leaves the same suggestions, so only the edit can let go of the choice.
        type_keys(&mut rt, " ");
        frames(&mut rt);
        assert_eq!(rt.state.open_pr.input.text, "infra ");
        assert_eq!(rt.state.queue.suggestions().len(), 1);
        assert_eq!(rt.state.open_pr.suggestion, None);

        // Chosen again, Enter opens it the way its reference would be.
        rt.update(|s, _| s.open_pr.input = rune::TextEdit::new("infra".to_string()));
        frames(&mut rt);
        window_key(&mut rt, Key::Down, plain());
        assert_eq!(rt.state.open_pr.suggestion, Some(0));
        window_key(&mut rt, Key::Enter, plain());
        frames(&mut rt);
        assert_eq!(
            rt.state.open_pr.input.text,
            "https://github.com/acme/infra/pull/2"
        );
    }

    #[test]
    fn turning_the_queue_off_in_settings_deletes_its_snapshot() {
        let home = tempfile::tempdir().unwrap();
        let paths = scratch_home_paths(home.path());
        let file = paths.review_queue_file().unwrap().to_path_buf();
        let mut kept = ReviewQueue::default();
        fill(
            &mut kept,
            vec![item("acme/app", 1, "Fix token refresh race")],
            Utc::now(),
        );
        kept.save(&file).unwrap();
        assert!(file.exists());

        let mut state = start_page_app(home.path()).with_review_queue_snapshot(file.clone());
        state.app_config.review_queue.enabled = true;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut state = state.with_review_queue_providers(fake_providers(
            Vec::new(),
            Vec::new(),
            calls,
            None,
            Arc::new(AtomicUsize::new(0)),
        ));
        // A snooze next to it, kept as a snooze is kept.
        let snooze_file = file.with_file_name("review_queue_snoozed.json");
        let key = state.queue.rows()[0].row.item.key.clone();
        state.ask_snooze_review_queue_row(&key);
        state.snooze_review_queue_row(SnoozeUntil::Changed);
        assert!(snooze_file.exists());
        state.open_settings();
        state.settings.draft.review_queue.enabled = false;
        assert!(state.save_settings(true));
        assert!(!file.exists(), "the snapshot was deleted");
        assert!(!snooze_file.exists(), "the snoozes were deleted");
        assert!(state.queue.rows().is_empty());
    }

    #[test]
    fn the_badge_snoozing_and_bringing_back_ask_no_host() {
        use glintdiff_core::review_queue::sample::{SampleQueue, sample_queue};
        use glintdiff_core::review_queue::text::{
            CHANGED_SINCE_OPENED, snoozed_sentence, unsnoozed_sentence,
        };

        let home = tempfile::tempdir().unwrap();
        let file = scratch_home_paths(home.path())
            .review_queue_file()
            .unwrap()
            .to_path_buf();
        let snooze_file = file.with_file_name("review_queue_snoozed.json");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut state = start_page_app(home.path()).with_review_queue_snapshot(file);
        state.clock = glintdiff_core::review_queue::sample::sample_clock();
        state.app_config.review_queue.enabled = true;
        let mut state = state.with_review_queue_providers(fake_providers(
            Vec::new(),
            Vec::new(),
            Arc::clone(&calls),
            None,
            Arc::new(AtomicUsize::new(0)),
        ));
        state.fill_review_queue(sample_queue(SampleQueue::LocalFirst));
        take_calls(&calls);
        let runs = state.queue.runs_started;
        let mut rt = polled_window(state);

        // The pull request that moved on since its review was opened here says so; the two
        // snoozed ones are not in Needs review.
        let drawn = drawn_text(&rt);
        assert!(drawn.contains(CHANGED_SINCE_OPENED), "{drawn}");
        assert!(drawn.contains("z snooze"), "{drawn}");
        let shown = numbers(&rt.state);
        assert!(shown.contains(&412), "{shown:?}");
        assert!(!shown.contains(&1203) && !shown.contains(&77), "{shown:?}");

        // `z` asks until when; `t` snoozes it until tomorrow, and the file keeps it.
        let at = shown.iter().position(|n| *n == 412).unwrap();
        let key = rt.state.queue.rows()[at].row.item.key.clone();
        rt.update(|s, _| s.set_start_cursor(StartRow::Queue(at)));
        window_key(&mut rt, Key::Text("z".into()), plain());
        frames(&mut rt);
        assert!(rt.find(QUEUE_SNOOZE_KEY).is_some());
        window_key(&mut rt, Key::Text("t".into()), plain());
        frames(&mut rt);
        assert!(rt.find(QUEUE_SNOOZE_KEY).is_none());
        assert!(!numbers(&rt.state).contains(&412));
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some(snoozed_sentence(&key, SnoozeUntil::Tomorrow).as_str())
        );
        let kept = glintdiff_core::review_queue::Snoozes::load(&snooze_file);
        assert!(matches!(
            kept.get(&key).map(|snooze| &snooze.end),
            Some(glintdiff_core::review_queue::SnoozeEnd::At { .. })
        ));

        // The Snoozed view lists it with the other two, and `u` brings it back.
        let snoozed = rt
            .state
            .queue
            .views()
            .iter()
            .position(|(view, _)| view.name == "Snoozed")
            .expect("the Snoozed view");
        rt.update(|s, _| s.select_review_queue_view(snoozed));
        frames(&mut rt);
        let listed = numbers(&rt.state);
        for number in [412, 1203, 77] {
            assert!(listed.contains(&number), "{listed:?}");
        }
        assert!(drawn_text(&rt).contains("u bring back"));
        let at = listed.iter().position(|n| *n == 412).unwrap();
        rt.update(|s, _| s.set_start_cursor(StartRow::Queue(at)));
        window_key(&mut rt, Key::Text("u".into()), plain());
        frames(&mut rt);
        assert!(!numbers(&rt.state).contains(&412));
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some(unsnoozed_sentence(&key).as_str())
        );
        assert!(
            glintdiff_core::review_queue::Snoozes::load(&snooze_file)
                .get(&key)
                .is_none()
        );

        // A row's own button asks too, and the question's buttons answer it.
        rt.update(|s, _| s.select_review_queue_view(0));
        frames(&mut rt);
        let other = rt.state.queue.rows()[0].row.item.key.clone();
        click(&mut rt, &queue_row_snooze_key(&other));
        frames(&mut rt);
        assert!(rt.find(QUEUE_SNOOZE_KEY).is_some());
        assert!(
            !rt.state.open_pr.open,
            "the press was the button's, not the row's"
        );
        click(&mut rt, QUEUE_SNOOZE_CHANGED_KEY);
        frames(&mut rt);
        assert!(
            rt.state.queue.snooze.is_none(),
            "{:?}",
            rt.state.status_message
        );
        assert!(
            !rt.state
                .queue
                .rows()
                .iter()
                .any(|shown| shown.row.item.key == other)
        );

        // None of it asked a host.
        assert!(take_calls(&calls).is_empty());
        assert_eq!(rt.state.queue.runs_started, runs);
    }

    #[test]
    fn after_publishing_n_opens_the_next_row_of_the_view_it_was_opened_from() {
        use glintdiff_core::pull_request::OpenedPullRequest;
        use glintdiff_core::review_queue::LocalFacts;

        let fx = create_fixture();
        let key = fetch_pull_request_locally(&fx);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let state = AppState::from_config(fx.config.clone(), false).with_review_queue_providers(
            fake_providers(
                Vec::new(),
                Vec::new(),
                Arc::clone(&calls),
                None,
                Arc::new(AtomicUsize::new(0)),
            ),
        );
        let mut rt = polled_window(state);
        // Newest first: #7 is the pull request on screen, #6 has no clone here, #5 comes next.
        let mut queue = ReviewQueue::default();
        let now = rt.state.clock.now();
        fill(
            &mut queue,
            vec![
                item("acme/app", 7, "Clamp the discount"),
                item("acme/app", 6, "No clone of this one"),
                item("acme/app", 5, "Next one"),
            ],
            now,
        );
        let local = queue.local_request().unwrap();
        let six = item("acme/app", 6, "").key;
        for event in [
            QueueEvent::Local {
                updates: vec![(
                    six,
                    LocalFacts {
                        clone: None,
                        remote: None,
                        reviewed_files: 0,
                        flagged_files: 0,
                        open_comments: 0,
                        unpublished_comments: 0,
                        last_opened_head: None,
                    },
                )],
            },
            QueueEvent::Finished,
        ] {
            queue.apply(local.seq, event, now);
        }
        rt.update(|s, _| s.fill_review_queue(queue));
        let order = numbers(&rt.state);
        let seven = item("acme/app", 7, "").key;
        let five = item("acme/app", 5, "").key;

        // The row opened from the first view is fetched and shown.
        let opened = OpenedPullRequest {
            key: key.clone(),
            target: key.target(),
            pull_request: rt_pull_request(&fx, &key),
            head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
            head_in_fork: false,
            notices: Vec::new(),
        };
        rt.update(|s, _| {
            s.queue.opening = Some(("Needs review".to_string(), seven.clone()));
            s.finish_open_pull_request(Ok(opened));
        });
        settle_frames(&mut rt);
        assert_eq!(
            rt.state.queue.opened.as_ref().map(|o| o.key.clone()),
            Some(seven.clone())
        );

        // Published: the status line names the key, and nothing opens on its own.
        rt.update(|s, _| {
            s.apply_worker_resp(crate::worker::WorkerResp::ReviewPublished {
                message: "1 comment".into(),
            })
        });
        settle_frames(&mut rt);
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some("Published PR review: 1 comment · N opens the next pull request in Needs review.")
        );
        assert!(!rt.state.open_pr.open);

        // `N` goes on in that view: #6 has no clone and is skipped, #5 is looked up.
        window_key(&mut rt, Key::Text("N".into()), plain());
        frames(&mut rt);
        assert!(rt.state.open_pr.open, "{order:?}");
        assert_eq!(
            rt.state.open_pr.input.text,
            five.reference().to_string(),
            "{:?}",
            rt.state.status_message
        );
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some("Next in Needs review: opening acme/app #5…")
        );

        // After the last row the view is done, in one sentence.
        rt.update(|s, _| {
            s.close_open_pull_request();
            if let Some(opened) = s.queue.opened.as_mut() {
                opened.key = five.clone();
            }
        });
        window_key(&mut rt, Key::Text("N".into()), plain());
        assert!(!rt.state.open_pr.open);
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some(
                "Needs review is done: no pull request with a clone here comes after acme/app #5."
            )
        );
        assert!(take_calls(&calls).is_empty());
        assert_eq!(rt.state.queue.runs_started, 0);
    }

    #[test]
    fn n_moves_past_a_row_whose_clone_was_not_found_before_any_local_join() {
        use glintdiff_core::pull_request::OpenedPullRequest;

        let fx = create_fixture();
        let key = fetch_pull_request_locally(&fx);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let state = AppState::from_config(fx.config.clone(), false).with_review_queue_providers(
            fake_providers(
                Vec::new(),
                Vec::new(),
                Arc::clone(&calls),
                None,
                Arc::new(AtomicUsize::new(0)),
            ),
        );
        let mut rt = polled_window(state);
        // Newest first: #7 is on screen, #6 is of a repository with no clone here, #5 comes
        // after it. No local join has run, so nothing is known about #6's clone.
        let mut queue = ReviewQueue::default();
        let now = rt.state.clock.now();
        fill(
            &mut queue,
            vec![
                item("acme/app", 7, "Clamp the discount"),
                item("acme/elsewhere", 6, "No clone of this one"),
                item("acme/app", 5, "Next one"),
            ],
            now,
        );
        rt.update(|s, _| s.fill_review_queue(queue));
        let seven = item("acme/app", 7, "").key;
        let six = item("acme/elsewhere", 6, "").key;
        let five = item("acme/app", 5, "").key;
        let opened = OpenedPullRequest {
            key: key.clone(),
            target: key.target(),
            pull_request: rt_pull_request(&fx, &key),
            head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
            head_in_fork: false,
            notices: Vec::new(),
        };
        rt.update(|s, _| {
            s.queue.opening = Some(("Needs review".to_string(), seven.clone()));
            s.finish_open_pull_request(Ok(opened));
        });
        settle_frames(&mut rt);

        // `N` looks for #6's clone and finds none.
        window_key(&mut rt, Key::Text("N".into()), plain());
        frames(&mut rt);
        assert_eq!(rt.state.open_pr.input.text, six.reference().to_string());
        assert!(
            rt.state.open_pr.error.is_some(),
            "{:?}",
            rt.state.status_message
        );
        let row = (0..)
            .map_while(|at| rt.state.queue_row_at(at))
            .find(|shown| shown.row.item.key == six)
            .expect("the row of #6");
        assert!(
            matches!(&row.row.local, Known::Known(local) if local.clone.is_none()),
            "{:?}",
            row.row.local
        );

        // Closed and pressed again, `N` goes past it to #5 instead of looking for #6 again.
        rt.update(|s, _| s.close_open_pull_request());
        window_key(&mut rt, Key::Text("N".into()), plain());
        frames(&mut rt);
        assert_eq!(
            rt.state.open_pr.input.text,
            five.reference().to_string(),
            "{:?}",
            rt.state.status_message
        );
        assert!(take_calls(&calls).is_empty());
    }

    #[test]
    fn the_empty_snoozed_view_does_not_offer_a_refresh() {
        let home = tempfile::tempdir().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut state = start_page_app(home.path());
        state.app_config.review_queue.enabled = true;
        let mut state = state.with_review_queue_providers(fake_providers(
            Vec::new(),
            Vec::new(),
            Arc::clone(&calls),
            None,
            Arc::new(AtomicUsize::new(0)),
        ));
        // Nothing is listed at all: the view of snoozed rows still has nothing to fetch.
        state.fill_review_queue(ReviewQueue::default());
        let snoozed = state
            .queue
            .views()
            .iter()
            .position(|(_, query)| query.shows_snoozed())
            .expect("the Snoozed view");
        state.select_review_queue_view(snoozed);
        take_calls(&calls);
        let rt = polled_window(state);
        let drawn = drawn_text(&rt);
        assert!(
            drawn.contains("No pull request is snoozed. z on a row snoozes it."),
            "{drawn}"
        );
        assert!(!drawn.contains("Press r to refresh"), "{drawn}");
        assert!(take_calls(&calls).is_empty());
    }

    #[test]
    fn leaving_home_drops_an_unanswered_snooze_question() {
        let fx = create_fixture();
        let mut state = AppState::from_config(fx.config.clone(), false);
        let mut queue = ReviewQueue::default();
        let now = state.clock.now();
        fill(&mut queue, vec![item("acme/app", 7, "Snooze me")], now);
        state.fill_review_queue(queue);
        state.toggle_start_page();
        assert!(state.start_page_open);
        let seven = item("acme/app", 7, "").key;
        state.ask_snooze_review_queue_row(&seven);
        assert!(state.queue.snooze.is_some());
        state.toggle_start_page();
        assert!(!state.start_page_open);
        assert!(state.queue.snooze.is_none());
    }

    /// Applies `items` as the involvement listing of a run, as its events arrive.
    fn arrive(state: &mut AppState, items: Vec<QueueItem>) {
        let now = state.clock.now();
        let view = ViewQuery::parse("review-requested:@me").unwrap();
        let request = state
            .queue
            .queue
            .refresh_request(&view, now, std::time::Duration::from_secs(60), true)
            .unwrap();
        state.apply_queue_events(
            request.seq,
            vec![
                QueueEvent::Hosts {
                    hosts: vec!["github.com".to_string()],
                },
                QueueEvent::Listed {
                    host: "github.com".to_string(),
                    login: "niklas".to_string(),
                    search: None,
                    items,
                    truncated: false,
                },
                QueueEvent::Finished,
            ],
        );
    }

    fn items(numbers: &[u64]) -> Vec<QueueItem> {
        numbers
            .iter()
            .map(|&number| item("acme/app", number, &format!("Change {number}")))
            .collect()
    }

    #[test]
    fn the_home_cursor_stays_on_what_it_was_on_while_the_queue_changes() {
        let mut state = AppState::from_config(create_fixture().config, false);
        state.start_page_scene(true);
        let now = state.clock.now();
        state.review_queue_scene(true, |queue| fill(queue, items(&[1, 2]), now));

        // On a repository: rows that arrive above it leave it on that repository.
        state.set_start_cursor(StartRow::Recent(2));
        arrive(&mut state, items(&[1, 2, 3, 4]));
        assert_eq!(numbers(&state), [4, 3, 2, 1]);
        assert_eq!(state.start_cursor(), StartRow::Recent(2));
        arrive(&mut state, items(&[5]));
        assert_eq!(state.start_cursor(), StartRow::Recent(2));

        // On a pull request: it stays on that pull request wherever its row goes.
        arrive(&mut state, items(&[1, 2]));
        state.set_start_cursor(StartRow::Queue(0));
        assert_eq!(state.queue.rows()[0].row.item.key.number, 2);
        arrive(&mut state, items(&[1, 2, 3, 4]));
        let StartRow::Queue(at) = state.start_cursor() else {
            panic!("the cursor left the queue: {:?}", state.start_cursor());
        };
        assert_eq!(state.queue.rows()[at].row.item.key.number, 2);
        assert_eq!(at, 2);

        // Its row gone: the row that took its place.
        arrive(&mut state, items(&[1, 3, 4]));
        assert_eq!(state.start_cursor(), StartRow::Queue(2));
        assert_eq!(state.queue.rows()[2].row.item.key.number, 1);

        // A filter: the same pull request while it is shown, "Open pull request" when the
        // view has no rows left.
        state.set_start_cursor(StartRow::Queue(1));
        assert_eq!(state.queue.rows()[1].row.item.key.number, 3);
        state.set_review_queue_filter("Change 3");
        assert_eq!(numbers(&state), [3]);
        assert_eq!(state.start_cursor(), StartRow::Queue(0));
        state.set_review_queue_filter("nothing-matches-this");
        assert!(numbers(&state).is_empty());
        assert_eq!(state.start_cursor(), StartRow::OpenPullRequest);

        // An action stays the action.
        state.set_review_queue_filter("");
        assert_eq!(state.start_cursor(), StartRow::OpenPullRequest);
    }

    /// Writes a snapshot that is fresh now, so a refresh that is not forced asks nothing.
    fn fresh_snapshot(home: &Path) -> std::path::PathBuf {
        let file = scratch_home_paths(home)
            .review_queue_file()
            .unwrap()
            .to_path_buf();
        let mut kept = ReviewQueue::default();
        fill(&mut kept, items(&[1, 2]), Utc::now());
        kept.save(&file).unwrap();
        file
    }

    fn await_queue(rt: &mut Runtime<AppState>) {
        let started = std::time::Instant::now();
        while !rt.state.review_queue_loaded() || rt.state.queue.is_running() {
            assert!(started.elapsed() < std::time::Duration::from_secs(10));
            std::thread::sleep(std::time::Duration::from_millis(5));
            rt.frame(1.0 / 60.0);
        }
        frames(rt);
    }

    #[test]
    fn a_refresh_asked_for_before_the_snapshot_is_read_is_forced_once_it_is() {
        let home = tempfile::tempdir().unwrap();
        let repos = tempfile::tempdir().unwrap();
        let app = scratch_repository(
            repos.path(),
            "example-app",
            "feature/proj-128-csv-export",
            APP_FILE,
            None,
        );
        let file = fresh_snapshot(home.path());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let providers = fake_providers(
            items(&[1, 2]),
            Vec::new(),
            Arc::clone(&calls),
            None,
            Arc::new(AtomicUsize::new(0)),
        );

        // The palette's "Refresh Review Queue" from a review: Home, and one forced run,
        // although the snapshot is fresh and is still being read.
        let mut state = window_app(home.path(), &app).with_review_queue_snapshot(file.clone());
        state.app_config.review_queue.enabled = true;
        state.background.set_wait(false);
        let mut state = state.with_review_queue_providers(Arc::clone(&providers));
        state.settle();
        let mut rt = polled_window(state);
        assert!(!rt.state.review_queue_loaded());
        rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::RefreshReviewQueue));
        assert!(rt.state.shows_start_page());
        await_queue(&mut rt);
        assert_eq!(rt.state.queue.runs_started, 1);

        // `r` on Home before the snapshot is read: one forced run once it is.
        let mut state = start_page_app(home.path()).with_review_queue_snapshot(file);
        state.app_config.review_queue.enabled = true;
        state.background.set_wait(false);
        let mut state = state.with_review_queue_providers(providers);
        assert!(!state.review_queue_loaded());
        state.refresh_review_queue();
        assert_eq!(state.queue.runs_started, 0);
        let mut rt = polled_window(state);
        await_queue(&mut rt);
        assert_eq!(rt.state.queue.runs_started, 1);
    }

    #[test]
    fn the_open_pull_request_prompt_reads_the_snapshot_without_asking_a_host() {
        let home = tempfile::tempdir().unwrap();
        let repos = tempfile::tempdir().unwrap();
        let app = scratch_repository(
            repos.path(),
            "example-app",
            "feature/proj-128-csv-export",
            APP_FILE,
            None,
        );
        let file = fresh_snapshot(home.path());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let runs = Arc::new(AtomicUsize::new(0));
        let mut state = window_app(home.path(), &app).with_review_queue_snapshot(file);
        state.app_config.review_queue.enabled = true;
        let state = state.with_review_queue_providers(fake_providers(
            Vec::new(),
            Vec::new(),
            Arc::clone(&calls),
            None,
            Arc::clone(&runs),
        ));
        let mut rt = polled_window(state);
        assert!(!rt.state.review_queue_loaded());

        window_key(&mut rt, Key::Text("#".into()), plain());
        frames(&mut rt);
        assert!(rt.state.open_pr.open);
        assert_eq!(rt.state.queue.suggestions().len(), 2);
        assert!(rt.find(&queue_suggestion_key(0)).is_some());
        assert_eq!(rt.state.queue.runs_started, 0);
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        assert!(take_calls(&calls).is_empty());
    }

    fn drain_queue_io(state: &mut AppState) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            state.poll_review_queue();
            if !state.queue_io_pending() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for background queue I/O"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn serialized_async_snooze_adopts_cross_instance_merge_and_retries_failed_write() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot_file = dir.path().join("review_queue.json");
        let snooze_file = dir.path().join("review_queue_snoozed.json");
        let now = sample_clock().now();
        let mut queue = ReviewQueue::default();
        fill(&mut queue, items(&[5, 6, 7]), now);

        let mut state = AppState::from_config(create_fixture().config, false)
            .with_review_queue_snapshot(snapshot_file)
            .load_in_background();
        state.clock = sample_clock();
        state.fill_review_queue(queue);

        let five = item("acme/app", 5, "").key;
        let six = item("acme/app", 6, "").key;
        let seven = item("acme/app", 7, "").key;

        // Another running instance snoozed #5 on disk.
        let mut other = glintdiff_core::review_queue::ReviewQueue::default();
        fill(&mut other, items(&[5, 6, 7]), now);
        assert!(other.snooze(&five, SnoozeUntil::Tomorrow, &sample_clock()));
        other.save_snoozes(&snooze_file, now).unwrap();

        // This async window snoozes #7; polling adopts #5 from the other instance into memory.
        state.ask_snooze_review_queue_row(&seven);
        state.snooze_review_queue_row(SnoozeUntil::Changed);
        drain_queue_io(&mut state);
        assert!(
            state.queue.queue.snooze_of(&five).is_some(),
            "cross-instance snooze for #5 must be adopted in memory"
        );
        assert!(state.queue.queue.snooze_of(&seven).is_some());
        assert_eq!(numbers(&state), vec![6]);
        let on_disk = glintdiff_core::review_queue::Snoozes::load(&snooze_file);
        assert!(on_disk.get(&five).is_some());
        assert!(on_disk.get(&seven).is_some());

        // Make snooze_file fail to write by replacing it with a directory.
        std::fs::remove_file(&snooze_file).unwrap();
        std::fs::create_dir(&snooze_file).unwrap();
        state.ask_snooze_review_queue_row(&six);
        state.snooze_review_queue_row(SnoozeUntil::Changed);
        drain_queue_io(&mut state);
        assert!(
            state.queue.queue.has_snooze_changes(),
            "failed async snooze save must restore pending changes for retry"
        );
        assert!(
            state.status_message.as_deref().is_some_and(|msg| {
                msg.starts_with("Could not keep the snoozed pull requests for the next start:")
            }),
            "failed async snooze save must surface an error in status_message: {:?}",
            state.status_message
        );

        // Restore a writable path and unsnooze #7: both the restored #6 snooze and the newer
        // #7 unsnooze are written in chronological order.
        std::fs::remove_dir(&snooze_file).unwrap();
        state.unsnooze_review_queue_row(&seven);
        drain_queue_io(&mut state);
        assert!(!state.queue.queue.has_snooze_changes());
        let on_disk = glintdiff_core::review_queue::Snoozes::load(&snooze_file);
        assert!(
            on_disk.get(&six).is_some(),
            "retried snooze #6 must persist"
        );
        assert!(
            on_disk.get(&seven).is_none(),
            "newer unsnooze #7 must persist"
        );
    }

    #[test]
    fn serialized_async_turn_off_deletes_files_after_inflight_saves() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot_file = dir.path().join("review_queue.json");
        let snooze_file = dir.path().join("review_queue_snoozed.json");
        let now = sample_clock().now();
        let mut queue = ReviewQueue::default();
        fill(&mut queue, items(&[5, 7]), now);
        queue.save(&snapshot_file).unwrap();

        let mut state = AppState::from_config(create_fixture().config, false)
            .with_review_queue_snapshot(snapshot_file.clone())
            .load_in_background();
        state.clock = sample_clock();
        state.fill_review_queue(queue);

        let seven = item("acme/app", 7, "").key;
        // Enqueue an async snooze save, then immediately disable the queue.
        state.ask_snooze_review_queue_row(&seven);
        state.snooze_review_queue_row(SnoozeUntil::Changed);
        state.app_config.review_queue.enabled = false;
        state.review_queue_setting_saved(true);
        drain_queue_io(&mut state);

        assert!(
            !snapshot_file.exists(),
            "snapshot must stay deleted after in-flight saves drain"
        );
        assert!(
            !snooze_file.exists(),
            "snooze file must stay deleted after in-flight saves drain"
        );
        assert!(state.queue.queue.snoozes().is_empty());
    }

    #[test]
    fn opened_from_survives_view_reorder_and_delete_in_settings() {
        let fx = create_fixture();
        let key = fetch_pull_request_locally(&fx);
        let state = AppState::from_config(fx.config.clone(), false)
            .with_review_queue_providers(Arc::new(|_| panic!("Next in Review Queue asks no host")));
        let now = sample_clock().now();
        let mut queue = ReviewQueue::default();
        fill(&mut queue, items(&[7, 5]), now);
        let mut rt = polled_window(state);
        rt.update(|s, _| s.fill_review_queue(queue));
        let seven = item("acme/app", 7, "").key;
        let opened = OpenedPullRequest {
            key: key.clone(),
            target: key.target(),
            pull_request: rt_pull_request(&fx, &key),
            head_oid: "0123456789abcdef0123456789abcdef01234567".into(),
            head_in_fork: false,
            notices: Vec::new(),
        };
        rt.update(|s, _| {
            s.queue.opening = Some(("Needs review".to_string(), seven.clone()));
            s.finish_open_pull_request(Ok(opened));
        });
        settle_frames(&mut rt);
        assert_eq!(rt.state.next_in_queue_view(), Some("Needs review"));

        // Reorder "Needs review" from index 0 to index 1.
        let mut views = glintdiff_core::review_queue::builtin_views();
        views.swap(0, 1);
        rt.update(|s, _| {
            s.app_config.review_queue.views = views.clone();
            s.sync_queue_views();
            s.select_review_queue_view(0);
        });
        settle_frames(&mut rt);
        assert_eq!(rt.state.queue.views()[1].0.name, "Needs review");
        assert_eq!(rt.state.next_in_queue_view(), Some("Needs review"));

        // Delete the view before "Needs review": it shifts back to index 0 and still resolves.
        views.remove(0);
        rt.update(|s, _| {
            s.app_config.review_queue.views = views.clone();
            s.sync_queue_views();
        });
        assert_eq!(rt.state.queue.views()[0].0.name, "Needs review");
        assert_eq!(rt.state.next_in_queue_view(), Some("Needs review"));

        // Delete "Needs review" itself: never redirects to whichever unrelated view is now index 0.
        views.remove(0);
        rt.update(|s, _| {
            s.app_config.review_queue.views = views;
            s.sync_queue_views();
        });
        assert_eq!(rt.state.next_in_queue_view(), None);
        rt.update(|s, _| s.next_in_review_queue());
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some("The view Needs review is no longer in the Review Queue.")
        );
    }

    #[test]
    fn ad_hoc_is_snoozed_filter_shows_bring_back_button_and_footer_hint() {
        use glintdiff_core::review_queue::sample::{SampleQueue, sample_queue};

        let mut state = AppState::from_config(create_fixture().config, false);
        state.clock = sample_clock();
        state.start_page_scene(true);
        state.fill_review_queue(sample_queue(SampleQueue::LocalFirst));
        let mut rt = window_runtime(state);
        settle(&mut rt);

        // Ordinary "Needs review" view filtered with ad-hoc `is:snoozed`.
        assert_eq!(
            rt.state.queue.views()[rt.state.queue.view_index()].0.name,
            "Needs review"
        );
        rt.update(|s, _| s.set_review_queue_filter("is:snoozed"));
        settle(&mut rt);
        assert_eq!(rt.state.queue.rows().len(), 2);
        let first_key = rt.state.queue.rows()[0].row.item.key.clone();
        let drawn = drawn_text(&rt);
        assert!(drawn.contains("Bring back"), "{drawn}");
        assert!(drawn.contains("u bring back"), "{drawn}");
        // Pressing the row's button brings it back instead of opening the Snooze dialog.
        click(&mut rt, &queue_row_snooze_key(&first_key));
        settle(&mut rt);
        assert!(rt.find(QUEUE_SNOOZE_KEY).is_none());
        assert!(rt.state.queue.queue.snooze_of(&first_key).is_none());
        assert_eq!(rt.state.queue.rows().len(), 1);
    }

    #[test]
    fn held_view_refresh_shows_status_note_and_github_settings_reset_freshness() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();

        let runs = Arc::new(AtomicUsize::new(0));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut state = start_page_app(dir.path());
        state.settings.config_path_override = Some(cfg_path);
        state.app_config.review_queue.enabled = true;
        let state = state.with_review_queue_providers(fake_providers(
            items(&[7]),
            Vec::new(),
            Arc::clone(&calls),
            None,
            Arc::clone(&runs),
        ));
        let mut rt = polled_window(state);
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        // Selecting Snoozed and pressing `r` shows the status note and starts no run.
        let snoozed_idx = rt
            .state
            .queue
            .views()
            .iter()
            .position(|(_, q)| q.shows_snoozed())
            .unwrap();
        rt.update(|s, _| {
            s.select_review_queue_view(snoozed_idx);
            s.refresh_review_queue();
        });
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(
            rt.state.status_message.as_deref(),
            Some(glintdiff_core::review_queue::text::HELD_VIEW_REFRESH_NOTE)
        );

        // Switch back to Needs review (which is fresh) and change `[github] token_env` in
        // Settings: attempt freshness resets and a new run starts immediately.
        rt.update(|s, _| {
            use glintdiff_core::provider_setup::{ProviderKind, SetupField};
            s.select_review_queue_view(0);
            s.open_settings();
            s.settings.provider_edits.insert(
                (ProviderKind::GitHub, SetupField::Token),
                rune::TextEdit::new("GH_CUSTOM_TOKEN"),
            );
            assert!(s.save_settings(true));
        });
        settle_frames(&mut rt);
        assert_eq!(runs.load(Ordering::SeqCst), 2);
    }

    /// A review of the fixture with the queue on, two rows listed by `providers`' host.
    fn queue_page_review(
        home: &std::path::Path,
        fx: &Fixture,
        calls: &Arc<Mutex<Vec<String>>>,
    ) -> Runtime<AppState> {
        queue_page_with(
            home,
            fx,
            calls,
            vec![
                item("acme/app", 1, "Fix token refresh race"),
                item("acme/web", 2, "New onboarding flow"),
            ],
        )
    }

    /// The page's review with sixty rows, more than the window shows: `acme/app#400` to
    /// `#459`, of which `#412` has the long sample details.
    fn queue_page_long(
        home: &std::path::Path,
        fx: &Fixture,
        calls: &Arc<Mutex<Vec<String>>>,
    ) -> Runtime<AppState> {
        let rows = (400..460)
            .map(|n| item("acme/app", n, &format!("Change number {n}")))
            .collect();
        queue_page_with(home, fx, calls, rows)
    }

    fn queue_page_with(
        home: &std::path::Path,
        fx: &Fixture,
        calls: &Arc<Mutex<Vec<String>>>,
        requested: Vec<QueueItem>,
    ) -> Runtime<AppState> {
        let providers = fake_providers(
            requested,
            Vec::new(),
            Arc::clone(calls),
            None,
            Arc::new(AtomicUsize::new(0)),
        );
        let mut state = window_app(home, &fx.config.repo_path);
        state.app_config.review_queue.enabled = true;
        polled_window(state.with_review_queue_providers(providers))
    }

    #[test]
    fn q_opens_the_review_queue_page_over_the_review_and_esc_goes_back_to_it() {
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_review(home.path(), &fx, &calls);
        assert!(rt.state.workspace.is_some());
        assert!(rt.find(crate::queue_page_ui::QUEUE_PAGE_KEY).is_none());
        assert!(
            take_calls(&calls).is_empty(),
            "nothing is asked over a review"
        );

        window_key(&mut rt, Key::Text("Q".into()), shift());
        assert!(rt.state.queue.page.open);
        assert!(!rt.state.start_page_open);
        assert!(rt.find(crate::queue_page_ui::QUEUE_PAGE_KEY).is_some());
        assert!(
            rt.find(crate::queue_page_ui::QUEUE_PAGE_SIDEBAR_KEY)
                .is_some()
        );
        // The page asked for the view, and for the details of the row it selected.
        let asked = take_calls(&calls);
        assert!(asked.contains(&"list:requested".to_string()), "{asked:?}");
        let first = rt.state.queue.rows()[0].row.item.key.clone();
        assert!(
            asked.contains(&format!("detail:{}", first.number)),
            "{asked:?}"
        );
        let detail = rt.state.queue.page.detail.clone().unwrap();
        assert_eq!(detail.key, first);
        assert_eq!(
            detail.status,
            glintdiff_core::review_queue::detail::DetailStatus::Loaded
        );
        assert!(
            detail
                .branches
                .ends_with(&format!("maria/pr-{}", first.number))
        );
        assert!(rt.find(crate::queue_page_ui::QUEUE_PAGE_OPEN_KEY).is_some());
        assert!(
            rt.find(crate::queue_page_ui::QUEUE_PAGE_BROWSER_KEY)
                .is_some()
        );

        // Back on the same row, nothing is read again.
        window_key(&mut rt, Key::Text("j".into()), plain());
        window_key(&mut rt, Key::Text("k".into()), plain());
        let asked = take_calls(&calls);
        assert_eq!(
            asked.iter().filter(|c| c.starts_with("detail:")).count(),
            1,
            "only the second row was read: {asked:?}"
        );

        // `Esc` goes back to the review as it was, and the run stops with the page.
        window_key(&mut rt, Key::Escape, plain());
        assert!(!rt.state.queue.page.open);
        assert!(rt.find(crate::queue_page_ui::QUEUE_PAGE_KEY).is_none());
        assert!(rt.find("diff-pane").is_some());
        assert!(!rt.state.queue.is_running());

        // The title bar's button and the palette open it too.
        click(&mut rt, "btn-review-queue");
        frames(&mut rt);
        assert!(rt.state.queue.page.open);
        click(&mut rt, "btn-review-queue");
        frames(&mut rt);
        assert!(!rt.state.queue.page.open);
        rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::ShowReviewQueue));
        frames(&mut rt);
        assert!(rt.state.queue.page.open);
    }

    #[test]
    fn a_click_selects_a_row_of_the_page_and_enter_or_a_double_click_opens_it() {
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_review(home.path(), &fx, &calls);
        rt.update(|s, _| s.open_review_queue_page());
        frames(&mut rt);
        let second = rt.state.queue.rows()[1].row.item.key.clone();

        // A click selects and shows the details: nothing is opened.
        click(&mut rt, &crate::queue_page_ui::page_row_key(&second));
        frames(&mut rt);
        assert_eq!(rt.state.queue.page.cursor, 1);
        assert_eq!(
            rt.state.queue.page.detail.as_ref().map(|d| d.key.clone()),
            Some(second.clone())
        );
        assert!(!rt.state.open_pr.open);

        // Enter opens the selected row the way a row of Home opens.
        window_key(&mut rt, Key::Enter, plain());
        assert!(rt.state.open_pr.open);
        assert_eq!(rt.state.open_pr.input.text, second.reference().to_string());
        rt.update(|s, _| s.close_open_pull_request());
        frames(&mut rt);

        // So does a double click.
        let first = rt.state.queue.rows()[0].row.item.key.clone();
        let (x, y) = rt
            .find(&crate::queue_page_ui::page_row_key(&first))
            .unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        frames(&mut rt);
        assert!(rt.state.open_pr.open);
        assert_eq!(rt.state.open_pr.input.text, first.reference().to_string());
        assert_eq!(rt.state.queue.page.cursor, 0);
    }

    #[test]
    fn the_page_folds_its_views_when_narrow_or_by_hand_and_takes_turns_when_narrower() {
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_review(home.path(), &fx, &calls);
        rt.update(|s, _| s.open_review_queue_page());
        frames(&mut rt);
        assert!(rt.state.queue.page.sidebar_shown());

        // By hand: folded, and kept so.
        window_key(&mut rt, Key::Text("\\".into()), command());
        assert!(!rt.state.queue.page.sidebar_shown());
        assert!(
            rt.find(crate::queue_page_ui::QUEUE_PAGE_SIDEBAR_KEY)
                .is_none()
        );
        assert!(
            rt.find(crate::queue_page_ui::QUEUE_PAGE_SWITCHER_KEY)
                .is_some()
        );
        window_key(&mut rt, Key::Text("b".into()), ctrl());
        assert!(rt.state.queue.page.sidebar_shown());

        // By width: below the fold the views follow the width again once nothing was chosen
        // by hand.
        let mut page = crate::queue_page_ui::QueuePage::default();
        page.width = 880.0;
        assert!(!page.sidebar_shown() && !page.narrow());
        page.width = 1200.0;
        assert!(page.sidebar_shown());
        page.sidebar = Some(true);
        page.width = 500.0;
        assert!(page.narrow() && !page.sidebar_shown());

        // Narrow: the details take the place of the rows, with the way back.
        rt.update(|s, _| s.queue_page_laid_out(500.0));
        rt.update(|s, _| s.show_queue_page_detail());
        assert!(rt.state.queue.page.showing_detail);
        rt.update(|s, _| {
            assert!(s.queue.page.narrow());
        });
        window_key(&mut rt, Key::Escape, plain());
        assert!(!rt.state.queue.page.showing_detail);
        assert!(rt.state.queue.page.open);
        window_key(&mut rt, Key::Escape, plain());
        assert!(!rt.state.queue.page.open);
    }
    #[test]
    fn a_github_setting_saved_with_the_page_open_reads_the_details_with_it() {
        let home = tempfile::tempdir().unwrap();
        let cfg_path = home.path().join("config.toml");
        std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        // Each provider says which `token_env` it was built with.
        let providers: crate::review_queue_ui::QueueProviders = Arc::new(move |config| {
            vec![(
                "github.com".to_string(),
                Ok(Box::new(Fake {
                    requested: vec![
                        item("acme/app", 1, "Fix token refresh race"),
                        item("acme/web", 2, "New onboarding flow"),
                    ],
                    custom: Vec::new(),
                    calls: Arc::clone(&recorded),
                    gate: None,
                    tag: Some(config.github.token_env.clone().unwrap_or_default()),
                }) as Box<dyn ReviewQueueProvider>),
            )]
        });
        let mut state = window_app(home.path(), &fx.config.repo_path);
        state.settings.config_path_override = Some(cfg_path);
        state.app_config.review_queue.enabled = true;
        let mut rt = polled_window(state.with_review_queue_providers(providers));
        rt.update(|s, _| s.open_review_queue_page());
        frames(&mut rt);
        let asked = take_calls(&calls);
        assert!(
            asked
                .iter()
                .any(|c| c.starts_with("detail:") && c.ends_with(':')),
            "read with the settings as they were: {asked:?}"
        );
        assert!(matches!(
            rt.state.queue.page.detail.as_ref().map(|d| &d.status),
            Some(glintdiff_core::review_queue::detail::DetailStatus::Unavailable(_))
        ));

        rt.update(|s, _| {
            use glintdiff_core::provider_setup::{ProviderKind, SetupField};
            s.open_settings();
            s.settings.provider_edits.insert(
                (ProviderKind::GitHub, SetupField::Token),
                rune::TextEdit::new("GH_CUSTOM_TOKEN"),
            );
            assert!(s.save_settings(true));
        });
        settle_frames(&mut rt);
        assert!(rt.state.queue.page.open);
        // The row shown is read again with the settings as saved, not as the fetch began.
        let asked = take_calls(&calls);
        let details: Vec<&String> = asked.iter().filter(|c| c.starts_with("detail:")).collect();
        assert!(
            !details.is_empty() && details.iter().all(|c| c.ends_with(":GH_CUSTOM_TOKEN")),
            "{asked:?}"
        );
        assert_eq!(
            rt.state.queue.page.detail.as_ref().map(|d| &d.status),
            Some(&glintdiff_core::review_queue::detail::DetailStatus::Loaded)
        );
    }

    /// The key of the selected row, and of the first.
    fn selected_and_first(rt: &Runtime<AppState>) -> (QueueItemKey, QueueItemKey) {
        let rows = rt.state.queue.rows();
        (
            rows[rt.state.queue.page.cursor].row.item.key.clone(),
            rows[0].row.item.key.clone(),
        )
    }

    #[test]
    fn another_view_on_the_page_starts_at_its_first_row_scrolled_to_it() {
        use crate::queue_page_ui::{
            QUEUE_PAGE_DETAIL_SCROLL_KEY, QUEUE_PAGE_ROWS_KEY, page_row_key, page_view_key,
        };
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_long(home.path(), &fx, &calls);
        rt.update(|s, _| s.open_review_queue_page());
        frames(&mut rt);
        window_key(&mut rt, Key::End, plain());
        frames(&mut rt);
        assert_eq!(rt.state.queue.page.cursor, 59);
        let (last, first) = selected_and_first(&rt);
        assert!(row_is_visible(
            &rt,
            QUEUE_PAGE_ROWS_KEY,
            &page_row_key(&last)
        ));
        assert!(!row_is_visible(
            &rt,
            QUEUE_PAGE_ROWS_KEY,
            &page_row_key(&first)
        ));

        // "No open threads" lists the same rows (their threads are not known).
        click(&mut rt, &page_view_key(2));
        frames(&mut rt);
        assert_eq!(rt.state.queue.view_index(), 2);
        assert_eq!(rt.state.queue.rows().len(), 60);
        assert_eq!(rt.state.queue.page.cursor, 0, "starts at its first row");
        let (_, first) = selected_and_first(&rt);
        assert!(
            row_is_visible(&rt, QUEUE_PAGE_ROWS_KEY, &page_row_key(&first)),
            "and shows it"
        );

        // Another pull request's details start at their top.
        let rich = rt
            .state
            .queue
            .rows()
            .iter()
            .position(|r| r.row.item.key.number == 412)
            .unwrap();
        rt.update(|s, _| s.select_queue_page_row(rich));
        frames(&mut rt);
        // A description long enough to scroll.
        rt.update(|s, _| {
            use glintdiff_core::review_queue::detail::{
                DetailAnswer, DetailOutcome, PreparedDetail,
            };
            let row = s.queue_page_selected().unwrap().row.clone();
            let mut detail = glintdiff_core::review_queue::sample::sample_detail(&row.item);
            detail.body = "A paragraph of the description.\n\n".repeat(80);
            let outcome = DetailOutcome::Read(Ok(Box::new(PreparedDetail::prepare(detail))));
            let now = s.clock.now();
            s.queue.page.details.apply(
                DetailAnswer {
                    key: row.item.key.clone(),
                    outcome,
                },
                now,
            );
            s.sync_queue_detail();
        });
        frames(&mut rt);
        let facts = "queue-page-detail-facts";
        assert!(row_is_visible(&rt, QUEUE_PAGE_DETAIL_SCROLL_KEY, facts));
        let [left, top, width, height] = rect_of_key(&rt, QUEUE_PAGE_DETAIL_SCROLL_KEY);
        rt.wheel(left + width / 2.0, top + height / 2.0, -600.0);
        frames(&mut rt);
        assert!(
            !row_is_visible(&rt, QUEUE_PAGE_DETAIL_SCROLL_KEY, facts),
            "scrolled down"
        );
        window_key(&mut rt, Key::Text("j".into()), plain());
        frames(&mut rt);
        assert!(row_is_visible(&rt, QUEUE_PAGE_DETAIL_SCROLL_KEY, facts));
    }

    #[test]
    fn save_as_view_on_the_page_keeps_the_selected_pull_request() {
        let home = tempfile::tempdir().unwrap();
        let cfg_path = home.path().join("config.toml");
        std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_long(home.path(), &fx, &calls);
        rt.update(|s, _| {
            s.settings.config_path_override = Some(cfg_path.clone());
            s.open_review_queue_page();
        });
        frames(&mut rt);
        rt.update(|s, _| s.set_review_queue_filter("repo:acme/app"));
        frames(&mut rt);
        window_key(&mut rt, Key::End, plain());
        frames(&mut rt);
        let (selected, _) = selected_and_first(&rt);
        rt.update(|s, _| {
            s.begin_save_queue_view();
            s.queue.save_view_name = rune::TextEdit::new("Open ones");
            s.save_view_name_changed();
            s.save_queue_view();
        });
        frames(&mut rt);
        assert_eq!(
            rt.state.queue.views()[rt.state.queue.view_index()].0.name,
            "Open ones"
        );
        let (now_selected, _) = selected_and_first(&rt);
        assert_eq!(now_selected, selected, "the rows are the ones on screen");
        assert!(row_is_visible(
            &rt,
            crate::queue_page_ui::QUEUE_PAGE_ROWS_KEY,
            &crate::queue_page_ui::page_row_key(&selected)
        ));
    }

    #[test]
    fn the_selected_row_is_in_view_when_the_page_opens_again() {
        use crate::queue_page_ui::{QUEUE_PAGE_ROWS_KEY, page_row_key};
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_long(home.path(), &fx, &calls);
        rt.update(|s, _| s.open_review_queue_page());
        frames(&mut rt);
        window_key(&mut rt, Key::End, plain());
        frames(&mut rt);
        let (last, _) = selected_and_first(&rt);
        window_key(&mut rt, Key::Escape, plain());
        // Long enough for the rows to leave, with their scroll position.
        for _ in 0..20 {
            rt.frame(0.5);
        }
        assert!(rt.find(crate::queue_page_ui::QUEUE_PAGE_ROWS_KEY).is_none());
        window_key(&mut rt, Key::Text("Q".into()), shift());
        frames(&mut rt);
        assert_eq!(rt.state.queue.page.cursor, 59);
        assert!(row_is_visible(
            &rt,
            QUEUE_PAGE_ROWS_KEY,
            &page_row_key(&last)
        ));
    }

    #[test]
    fn a_view_moved_in_settings_under_the_page_starts_the_one_in_its_place_at_its_first_row() {
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_long(home.path(), &fx, &calls);
        rt.update(|s, _| s.open_review_queue_page());
        frames(&mut rt);
        click(&mut rt, &crate::queue_page_ui::page_view_key(2));
        frames(&mut rt);
        window_key(&mut rt, Key::End, plain());
        frames(&mut rt);
        assert_eq!(rt.state.queue.page.cursor, 59);
        // The chosen view moves: the view now in its place, which lists the same rows,
        // starts at its first row.
        let mut views = glintdiff_core::review_queue::builtin_views();
        views.swap(0, 2);
        rt.update(|s, _| {
            s.app_config.review_queue.views = views;
            s.sync_queue_views();
        });
        frames(&mut rt);
        assert_eq!(rt.state.queue.page.cursor, 0);
    }

    #[test]
    fn a_view_renamed_in_settings_under_the_page_keeps_its_selection() {
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_long(home.path(), &fx, &calls);
        rt.update(|s, _| s.open_review_queue_page());
        frames(&mut rt);
        click(&mut rt, &crate::queue_page_ui::page_view_key(2));
        frames(&mut rt);
        window_key(&mut rt, Key::End, plain());
        frames(&mut rt);
        assert_eq!(rt.state.queue.page.cursor, 59);
        let mut views = glintdiff_core::review_queue::builtin_views();
        views[2].name = "Renamed".to_string();
        rt.update(|s, _| {
            s.app_config.review_queue.views = views;
            s.sync_queue_views();
        });
        frames(&mut rt);
        assert_eq!(rt.state.queue.page.cursor, 59, "the same rows");
    }

    #[test]
    fn the_github_switch_and_the_queue_switch_saved_together_read_the_details_again() {
        let home = tempfile::tempdir().unwrap();
        let cfg_path = home.path().join("config.toml");
        std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        let providers: crate::review_queue_ui::QueueProviders = Arc::new(move |config| {
            vec![(
                "github.com".to_string(),
                Ok(Box::new(Fake {
                    requested: vec![item("acme/app", 1, "Fix token refresh race")],
                    custom: Vec::new(),
                    calls: Arc::clone(&recorded),
                    gate: None,
                    tag: Some(config.github.token_env.clone().unwrap_or_default()),
                }) as Box<dyn ReviewQueueProvider>),
            )]
        });
        let mut state = window_app(home.path(), &fx.config.repo_path);
        state.settings.config_path_override = Some(cfg_path);
        state.app_config.review_queue.enabled = true;
        let mut rt = polled_window(state.with_review_queue_providers(providers));
        rt.update(|s, _| s.open_review_queue_page());
        frames(&mut rt);
        take_calls(&calls);
        rt.update(|s, _| {
            use glintdiff_core::provider_setup::{ProviderKind, SetupField};
            s.open_settings();
            s.settings.provider_edits.insert(
                (ProviderKind::GitHub, SetupField::Token),
                rune::TextEdit::new("GH_CUSTOM_TOKEN"),
            );
            s.settings.draft.review_queue.refresh_after_minutes += 1;
            assert!(s.save_settings(true));
        });
        settle_frames(&mut rt);
        let asked = take_calls(&calls);
        assert!(
            asked.iter().any(|c| c == "detail:1:GH_CUSTOM_TOKEN"),
            "{asked:?}"
        );
    }

    #[test]
    fn in_a_narrow_window_another_view_s_or_the_filter_brings_the_rows_back() {
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_review(home.path(), &fx, &calls);
        rt.update(|s, _| s.open_review_queue_page());
        frames(&mut rt);
        rt.update(|s, _| s.queue_page_laid_out(500.0));
        frames(&mut rt);
        for key in ["/", "S"] {
            rt.update(|s, _| s.show_queue_page_detail());
            assert!(rt.state.queue.page.showing_detail);
            window_key(&mut rt, Key::Text(key.into()), plain());
            assert!(!rt.state.queue.page.showing_detail, "{key}");
            rt.update(|s, _| s.cancel_save_queue_view());
            frames(&mut rt);
        }
        // Another view with rows of its own ("No open threads").
        rt.update(|s, _| s.show_queue_page_detail());
        rt.update(|s, _| s.select_review_queue_view(2));
        assert!(!rt.state.queue.rows().is_empty());
        assert!(!rt.state.queue.page.showing_detail);
    }

    /// A window whose queue reads every detail from a provider built with `tag`.
    fn queue_page_tagged(
        home: &std::path::Path,
        fx: &Fixture,
        calls: &Arc<Mutex<Vec<String>>>,
        tag: &str,
    ) -> Runtime<AppState> {
        let recorded = Arc::clone(calls);
        let tag = tag.to_string();
        let providers: crate::review_queue_ui::QueueProviders = Arc::new(move |_| {
            vec![(
                "github.com".to_string(),
                Ok(Box::new(Fake {
                    requested: vec![
                        item("acme/app", 1, "Fix token refresh race"),
                        item("acme/app", 2, "New onboarding flow"),
                    ],
                    custom: Vec::new(),
                    calls: Arc::clone(&recorded),
                    gate: None,
                    tag: Some(tag.clone()),
                }) as Box<dyn ReviewQueueProvider>),
            )]
        });
        let mut state = window_app(home, &fx.config.repo_path);
        state.app_config.review_queue.enabled = true;
        let mut rt = polled_window(state.with_review_queue_providers(providers));
        rt.update(|s, _| s.open_review_queue_page());
        frames(&mut rt);
        assert!(take_calls(calls).iter().any(|c| c.starts_with("detail:")));
        rt
    }

    #[test]
    fn a_host_the_details_found_out_of_reach_holds_its_link_cards_and_the_reverse() {
        use glintdiff_core::link_preview::{FetchOutcome, LinkTarget};
        use glintdiff_core::providers::error::ProviderErrorKind;
        let link = |s: &AppState, url: &str| -> LinkTarget { s.link_card_target(url).unwrap() };
        let now = std::time::Instant::now();
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));

        // Signed out for the details is not signed out for the cards: a public repository
        // answers them without a login.
        let mut rt = queue_page_tagged(home.path(), &fx, &calls, "");
        rt.update(|s, _| {
            let pr = link(s, "https://github.com/acme/web/pull/9");
            s.link_card.previews.peek(pr.clone(), None, now);
            assert_eq!(s.link_card.previews.due(now), Some(pr));
        });

        // Out of reach for the details is out of reach for the cards.
        let mut rt = queue_page_tagged(home.path(), &fx, &calls, "offline");
        rt.update(|s, _| {
            let pr = link(s, "https://github.com/acme/web/pull/9");
            s.link_card.previews.peek(pr, None, now);
            assert_eq!(s.link_card.previews.due(now), None);
            assert_eq!(
                s.link_card
                    .previews
                    .card(now, &s.clock)
                    .and_then(|card| card.note().map(str::to_string))
                    .as_deref(),
                Some("GitHub could not be reached: offline?")
            );
        });

        // The reverse: a link card that found the host out of reach holds the next row.
        rt.update(|s, _| {
            s.link_card.previews = Default::default();
            s.queue.page.details.forget_failures();
            let issue = link(s, "https://github.com/acme/web/issues/10");
            s.link_card.previews.peek(issue.clone(), None, now);
            assert_eq!(s.link_card.previews.due(now), Some(issue.clone()));
            s.link_card.previews.answer(
                &issue.url,
                FetchOutcome::Failed {
                    kind: ProviderErrorKind::Unreachable,
                    retry_at: None,
                },
                now,
            );
        });
        frames(&mut rt);
        take_calls(&calls);
        window_key(&mut rt, Key::Text("j".into()), plain());
        frames(&mut rt);
        assert!(
            !take_calls(&calls).iter().any(|c| c.starts_with("detail:")),
            "the host is held"
        );
        assert_eq!(
            rt.state.queue.page.detail.as_ref().map(|d| &d.status),
            Some(
                &glintdiff_core::review_queue::detail::DetailStatus::Unavailable(
                    "github.com could not be reached: offline?".to_string()
                )
            )
        );
    }

    #[test]
    fn a_link_to_a_pull_request_the_page_read_shows_its_details_at_once() {
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_long(home.path(), &fx, &calls);
        rt.update(|s, _| s.open_review_queue_page());
        frames(&mut rt);
        let rich = rt
            .state
            .queue
            .rows()
            .iter()
            .position(|r| r.row.item.key.number == 412)
            .unwrap();
        rt.update(|s, _| s.select_queue_page_row(rich));
        frames(&mut rt);
        rt.update(|s, tx| {
            s.hover_link(Some("https://github.com/acme/app/pull/412"), None, tx);
            let now = std::time::Instant::now();
            assert_eq!(s.link_card.previews.due(now), None, "nothing to fetch");
            let card = s.link_card.previews.card(now, &s.clock).unwrap();
            assert!(!card.excerpt().is_empty(), "the description the page read");
        });
    }

    #[test]
    fn with_no_review_open_link_cards_are_fetched_only_by_a_state_that_asks_hosts() {
        let fx = create_fixture();
        let mut headless = AppState::from_config(fx.config.clone(), false);
        headless.workspace = None;
        assert!(headless.link_fetch_setup().is_none());

        let home = tempfile::tempdir().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_review(home.path(), &fx, &calls);
        rt.update(|s, _| s.workspace = None);
        let setup = rt.state.link_fetch_setup().unwrap();
        assert!(setup.repository.is_none() && setup.db_path.is_none());
    }

    #[test]
    fn the_details_on_their_way_are_an_activity_of_the_window() {
        use crate::activity_ui::summary;
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_review(home.path(), &fx, &calls);
        rt.update(|s, _| s.open_review_queue_page());
        frames(&mut rt);
        let key = rt
            .state
            .queue_page_selected()
            .map(|r| r.row.item.key.clone());
        let Some(key) = key else {
            panic!("the page has rows");
        };
        rt.update(|s, _| {
            let row = s.queue_page_selected().unwrap().row.clone();
            s.queue.page.details.mark_loading(&row);
        });
        assert_eq!(
            summary(&rt.state).as_deref(),
            Some(format!("Reading the details of {}#{}…", key.repo_path, key.number).as_str())
        );
        rt.update(|s, _| s.close_review_queue_page());
        assert_eq!(summary(&rt.state), None, "gone with the page");
    }

    #[test]
    fn in_a_narrow_window_a_click_selects_and_the_details_take_turns_with_the_rows() {
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_review(home.path(), &fx, &calls);
        rt.update(|s, _| {
            s.open_review_queue_page();
            s.queue_page_laid_out(500.0);
        });
        frames(&mut rt);
        rt.update(|s, _| s.queue_page_laid_out(500.0));
        frames(&mut rt);
        assert!(rt.state.queue.page.narrow());
        let second = rt.state.queue.rows()[1].row.item.key.clone();

        // A click only selects: the second press of a double click finds the row still there.
        click(&mut rt, &crate::queue_page_ui::page_row_key(&second));
        frames(&mut rt);
        assert_eq!(rt.state.queue.page.cursor, 1);
        assert!(!rt.state.queue.page.showing_detail);

        click(&mut rt, crate::queue_page_ui::QUEUE_PAGE_DETAILS_KEY);
        frames(&mut rt);
        assert!(rt.state.queue.page.showing_detail);
        assert!(rt.find(crate::queue_page_ui::QUEUE_PAGE_BACK_KEY).is_some());

        // The filter is with the rows: `f` brings them back before it takes the keyboard.
        window_key(&mut rt, Key::Text("f".into()), plain());
        assert!(!rt.state.queue.page.showing_detail);
    }

    #[test]
    fn show_start_page_from_the_palette_leaves_the_page_for_home() {
        let home = tempfile::tempdir().unwrap();
        let fx = create_fixture();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut rt = queue_page_review(home.path(), &fx, &calls);
        rt.update(|s, _| s.open_review_queue_page());
        frames(&mut rt);
        rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::ShowStartPage));
        frames(&mut rt);
        assert!(!rt.state.queue.page.open);
        assert!(rt.state.start_page_open);
        assert!(rt.find(crate::start_ui::START_PAGE_KEY).is_some());
        assert!(rt.state.queue_on_screen());
    }
}

/// Creating, editing, reordering and removing Review Queue views in Settings and on Home.
mod review_queue_views {
    use super::*;
    use crate::review_queue_ui::{
        QUEUE_EDIT_VIEWS_KEY, QUEUE_SAVE_VIEW_CARD_KEY, QUEUE_SAVE_VIEW_KEY,
        QUEUE_SAVE_VIEW_NAME_KEY, QUEUE_SAVE_VIEW_NOTICE_KEY, QueueScene,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::settings::SettingsSection;
    use crate::settings::views::{VIEW_NAME_INPUT_KEY, VIEW_QUERY_CHECK_KEY, VIEW_QUERY_INPUT_KEY};
    use glintdiff_core::review_queue::QueueView;
    use glintdiff_core::review_queue::view_settings::{
        BUILTIN_NOTE, CUSTOM_SEARCH_NOTE, SAVE_FILTER_FIRST,
    };

    /// What the terminal app's test of the same steps saves: the built-in views kept, Security
    /// added and moved above Mine, and Mine removed.
    const EDITED_VIEWS_TOML: &str = r#"[[review_queue.views]]
name = "Needs review"
query = "review-requested:@me"

[[review_queue.views]]
name = "Re-review"
query = "re-review:yes"

[[review_queue.views]]
name = "No open threads"
query = "review-requested:@me threads:resolved"

[[review_queue.views]]
name = "Has local drafts"
query = "in:queue local:drafts"

[[review_queue.views]]
name = "Security"
query = "org:acme label:security"

[[review_queue.views]]
name = "Snoozed"
query = "is:snoozed"
"#;

    fn view_names(rt: &Runtime<AppState>) -> Vec<String> {
        glintdiff_core::review_queue::view_settings::rows(
            &rt.state.settings.draft.review_queue.views,
        )
        .into_iter()
        .map(|row| row.name)
        .collect()
    }

    #[test]
    fn settings_views_start_from_the_builtins_and_a_save_writes_the_edited_list() {
        let fx = create_fixture();
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let mut state = app_without_cli_theme(&fx, glintdiff_core::config::AppConfig::default());
        state.settings.config_path_override = Some(cfg_path.clone());
        let mut rt = window_runtime(state);
        rt.update(|s, _| s.open_settings());
        settle(&mut rt);
        click(&mut rt, "settings-nav-views");
        settle(&mut rt);
        assert_eq!(rt.state.settings.section, SettingsSection::QueueViews);
        assert_eq!(text_of_key(&rt, "settings-views-builtin"), BUILTIN_NOTE);
        assert_eq!(text_of_key(&rt, "settings-view-4-summary"), "custom search");
        assert!(change_marks(&rt).is_empty());

        // A name that is taken is said while it is typed, and Add View adds nothing.
        click_shown(&mut rt, VIEW_NAME_INPUT_KEY);
        type_keys(&mut rt, "Mine");
        assert_eq!(
            text_of_key(&rt, "settings-view-draft-message"),
            "There is a view called Mine already."
        );
        // A query that cannot be read: the sentence, and the term it is about marked.
        rt.update(|s, _| {
            s.settings.view_name = rune::TextEdit::new("Security");
            s.settings.view_query = rune::TextEdit::new("org:acme milestone:q4");
            s.queue_view_draft_changed();
        });
        settle(&mut rt);
        assert_eq!(
            text_of_key(&rt, "settings-view-query-marked"),
            "org:acme milestone:q4"
        );
        assert!(
            text_of_key(&rt, VIEW_QUERY_CHECK_KEY)
                .contains("\"milestone:\" is not a filter GlintDiff knows."),
        );
        click_shown(&mut rt, "settings-view-submit");
        assert!(rt.state.settings.draft.review_queue.views.is_empty());
        assert!(
            text_of_key(&rt, "settings-views-notice").starts_with("✗ The query cannot be used:")
        );

        // A custom search says so as it is typed, and Add View adds it after the built-ins.
        click_shown(&mut rt, VIEW_QUERY_INPUT_KEY);
        rt.update(|s, _| {
            s.settings.view_query = rune::TextEdit::new("org:acme label:security");
            s.queue_view_draft_changed();
        });
        settle(&mut rt);
        assert_eq!(text_of_key(&rt, VIEW_QUERY_CHECK_KEY), CUSTOM_SEARCH_NOTE);
        click_shown(&mut rt, "settings-view-submit");
        assert_eq!(rt.state.settings.draft.review_queue.views.len(), 7);
        assert!(rt.state.settings.view_name.text.is_empty());

        // ↑ twice moves it above Snoozed and Mine; Remove on Mine removes it.
        click_shown(&mut rt, "settings-view-6-up");
        click_shown(&mut rt, "settings-view-5-up");
        click_shown(&mut rt, "settings-view-5-remove");
        assert_eq!(
            view_names(&rt),
            [
                "Needs review",
                "Re-review",
                "No open threads",
                "Has local drafts",
                "Security",
                "Snoozed"
            ]
        );
        assert!(change_marks(&rt).contains(&"settings-views-list-marked".to_string()));

        // Save writes the list, and the queue's tabs follow at once.
        rt.update(|s, _| {
            assert!(s.save_settings(true));
        });
        let text = std::fs::read_to_string(&cfg_path).unwrap();
        let block = format!(
            "[review_queue]\nenabled = false\nrefresh_after_minutes = 5\n\n{EDITED_VIEWS_TOML}"
        );
        assert!(text.contains(&block), "{text}");
        let tabs: Vec<&str> = rt
            .state
            .queue
            .views()
            .iter()
            .map(|(view, _)| view.name.as_str())
            .collect();
        assert_eq!(
            tabs,
            [
                "Needs review",
                "Re-review",
                "No open threads",
                "Has local drafts",
                "Security",
                "Snoozed"
            ]
        );
    }

    #[test]
    fn settings_views_restore_the_builtins_and_reset_and_revert_the_list() {
        let fx = create_fixture();
        let mut config = glintdiff_core::config::AppConfig::default();
        config.review_queue.views = vec![QueueView {
            name: "Mine".to_string(),
            query: "author:@me".to_string(),
        }];
        let mut rt = window_runtime(app_without_cli_theme(&fx, config));
        rt.update(|s, _| {
            s.open_settings();
            s.settings.section = SettingsSection::QueueViews;
        });
        settle(&mut rt);
        assert!(rt.find("settings-views-builtin").is_none());
        click_shown(&mut rt, "settings-views-restore");
        assert!(rt.state.settings.draft.review_queue.views.is_empty());
        assert_eq!(
            text_of_key(&rt, "settings-views-notice"),
            "✓ Restored the built-in views."
        );
        assert!(rt.find("settings-views-restore").is_none());

        // Revert puts the saved list back; Reset Section the built-in views again.
        click_shown(&mut rt, "settings-views-list-revert");
        assert_eq!(view_names(&rt), ["Mine"]);
        rt.update(|s, _| s.reset_settings_section(SettingsSection::QueueViews, true));
        settle(&mut rt);
        assert!(rt.state.settings.draft.review_queue.views.is_empty());

        // Removing the view being edited clears the form with it.
        click_shown(&mut rt, "settings-view-0-edit");
        assert_eq!(rt.state.settings.view_name.text, "Needs review");
        rt.update(|s, _| s.remove_queue_view(0));
        assert!(rt.state.settings.view_name.text.is_empty());
        assert!(rt.state.settings.views.draft.editing.is_none());
        rt.update(|s, _| {
            s.revert_setting(
                glintdiff_core::settings_changes::SettingId::ReviewQueueViews,
                true,
            )
        });
        settle(&mut rt);

        // Removing the last view brings the built-in views back.
        rt.update(|s, _| {
            s.revert_setting(
                glintdiff_core::settings_changes::SettingId::ReviewQueueViews,
                true,
            )
        });
        settle(&mut rt);
        click_shown(&mut rt, "settings-view-0-remove");
        assert!(rt.state.settings.draft.review_queue.views.is_empty());
        assert_eq!(
            text_of_key(&rt, "settings-views-notice"),
            "✓ Removed view Mine. It was the last one, so the built-in views are back."
        );

        // Reset to Defaults resets the views too.
        rt.update(|s, _| {
            s.revert_setting(
                glintdiff_core::settings_changes::SettingId::ReviewQueueViews,
                true,
            )
        });
        rt.update(|s, _| s.reset_settings_to_defaults(true));
        assert!(rt.state.settings.draft.review_queue.views.is_empty());
    }

    fn home_with_rows(cfg_path: &Path) -> Runtime<AppState> {
        let mut state = AppState::from_config(create_fixture().config, false);
        state.settings.config_path_override = Some(cfg_path.to_path_buf());
        crate::review_queue_scene(&mut state, Some(QueueScene::Rows));
        runtime(state, true)
    }

    #[test]
    fn save_as_view_keeps_the_view_with_the_filter_and_its_rows_are_the_ones_on_screen() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
        let mut rt = home_with_rows(&cfg_path);

        // Nothing to save without a filter.
        click(&mut rt, QUEUE_SAVE_VIEW_KEY);
        settle(&mut rt);
        assert_eq!(
            text_of_key(&rt, QUEUE_SAVE_VIEW_NOTICE_KEY),
            SAVE_FILTER_FIRST
        );
        assert!(rt.find(QUEUE_SAVE_VIEW_CARD_KEY).is_none());

        rt.update(|s, _| s.set_review_queue_filter("ci:passing"));
        settle(&mut rt);
        let shown: Vec<_> = rt
            .state
            .queue
            .rows()
            .iter()
            .map(|row| row.row.item.key.clone())
            .collect();
        assert!(!shown.is_empty());
        click(&mut rt, QUEUE_SAVE_VIEW_KEY);
        settle(&mut rt);
        assert!(rt.find(QUEUE_SAVE_VIEW_NOTICE_KEY).is_none());
        assert_eq!(
            text_of_key(&rt, "start-queue-save-view-query"),
            "review-requested:@me ci:passing"
        );

        // A name that is taken keeps the card open and says why.
        rt.update(|s, _| {
            s.queue.save_view_name = rune::TextEdit::new("Mine");
            s.save_view_name_changed();
        });
        settle(&mut rt);
        assert_eq!(
            text_of_key(&rt, "start-queue-save-view-problem"),
            "There is a view called Mine already."
        );
        click(&mut rt, "start-queue-save-view-save");
        settle(&mut rt);
        assert!(rt.find(QUEUE_SAVE_VIEW_CARD_KEY).is_some());
        assert!(rt.find(QUEUE_SAVE_VIEW_NAME_KEY).is_some());

        rt.update(|s, _| {
            s.queue.save_view_name = rune::TextEdit::new("Passing CI");
            s.save_view_name_changed();
        });
        click(&mut rt, "start-queue-save-view-save");
        settle(&mut rt);
        assert!(rt.find(QUEUE_SAVE_VIEW_CARD_KEY).is_none());
        assert!(rt.state.queue.filter.text.is_empty());
        let chosen = rt.state.queue.view_index();
        assert_eq!(rt.state.queue.views()[chosen].0.name, "Passing CI");
        let rows: Vec<_> = rt
            .state
            .queue
            .rows()
            .iter()
            .map(|row| row.row.item.key.clone())
            .collect();
        assert_eq!(rows, shown);
        let saved = glintdiff_core::config::AppConfig::load_from(&cfg_path).unwrap();
        assert_eq!(saved.review_queue.views.len(), 7);
        assert_eq!(
            saved.review_queue.views,
            rt.state.app_config.review_queue.views
        );
        assert!(saved.review_queue.enabled);
        assert!(
            rt.state
                .status_message
                .as_deref()
                .unwrap()
                .starts_with("Added view Passing CI. The built-in views are kept as your own.")
        );
    }

    /// Home with the scene's queue, in a window that takes keys, with `providers` counting
    /// every time a host would be asked.
    fn home_window_counting(cfg_path: &Path) -> (Runtime<AppState>, Arc<AtomicUsize>) {
        let mut state = AppState::from_config(create_fixture().config, false);
        state.settings.config_path_override = Some(cfg_path.to_path_buf());
        crate::review_queue_scene(&mut state, Some(QueueScene::Rows));
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&asked);
        let state = state.with_review_queue_providers(Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Vec::new()
        }));
        // Polled as the window is: a focus asked for by a press is given at the next frame.
        let mut rt = window_runtime(state);
        rt.poll = Some(crate::poll_state);
        settle(&mut rt);
        (rt, asked)
    }

    fn shown_keys(rt: &Runtime<AppState>) -> Vec<glintdiff_core::review_queue::QueueItemKey> {
        rt.state
            .queue
            .rows()
            .iter()
            .map(|row| row.row.item.key.clone())
            .collect()
    }

    #[test]
    fn a_custom_search_saved_with_its_filter_keeps_its_rows_without_asking_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
        let (mut rt, asked) = home_window_counting(&cfg_path);
        let runs = rt.state.queue.runs_started;

        // Mine, the built-in custom search, with a filter.
        rt.update(|s, _| s.select_review_queue_view(4));
        assert_eq!(rt.state.queue.views()[4].0.name, "Mine");
        rt.update(|s, _| s.set_review_queue_filter("-is:draft"));
        settle(&mut rt);
        let shown = shown_keys(&rt);
        assert!(!shown.is_empty());

        click(&mut rt, QUEUE_SAVE_VIEW_KEY);
        settle(&mut rt);
        rt.update(|s, _| {
            s.queue.save_view_name = rune::TextEdit::new("Mine, ready");
            s.save_view_name_changed();
        });
        click(&mut rt, "start-queue-save-view-save");
        settle(&mut rt);

        let chosen = rt.state.queue.view_index();
        assert_eq!(rt.state.queue.views()[chosen].0.name, "Mine, ready");
        assert_eq!(shown_keys(&rt), shown);
        assert_eq!(rt.state.queue.runs_started, runs);
        assert_eq!(asked.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_save_as_view_card_takes_the_typing_and_esc_cancels_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut rt, _) = home_window_counting(&dir.path().join("config.toml"));
        rt.update(|s, _| s.set_review_queue_filter("ci:passing"));
        settle(&mut rt);
        click(&mut rt, QUEUE_SAVE_VIEW_KEY);
        settle(&mut rt);
        assert!(field_has_focus(&rt, QUEUE_SAVE_VIEW_NAME_KEY));
        // Letters the start page would take (o, r, f, x) are the name.
        type_keys(&mut rt, "for x");
        assert_eq!(rt.state.queue.save_view_name.text, "for x");
        assert!(rt.state.open_pr.input.text.is_empty());

        // One Esc cancels the card from its field, and Home stays.
        window_key(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        assert!(rt.find(QUEUE_SAVE_VIEW_CARD_KEY).is_none());
        assert!(rt.state.shows_start_page());

        // Without the focus in the field, Esc still closes the card before anything else.
        click(&mut rt, QUEUE_SAVE_VIEW_KEY);
        settle(&mut rt);
        rt.update(|_, tx| tx.focus_when_shown(crate::start_ui::START_PAGE_KEY, false));
        settle(&mut rt);
        window_key(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        assert!(rt.find(QUEUE_SAVE_VIEW_CARD_KEY).is_none());
        assert!(rt.state.shows_start_page());
    }

    #[test]
    fn removing_a_custom_search_view_in_settings_drops_its_listing_from_the_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let file = dir.path().join("review_queue.json");
        let mut state = AppState::from_config(create_fixture().config, false);
        state.settings.config_path_override = Some(cfg_path);
        crate::review_queue_scene(&mut state, Some(QueueScene::Rows));
        let mut state = state.with_review_queue_snapshot(file.clone());
        state.queue.queue.save(&file).unwrap();
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("author:@me")
        );

        state.open_settings();
        let mut views = Vec::new();
        let mut form = glintdiff_core::review_queue::view_settings::ViewForm::default();
        assert!(form.remove(&mut views, 4));
        state.settings.draft.review_queue.views = views;
        assert!(state.save_settings(true));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("author:@me"), "{text}");
        assert_eq!(state.queue.views().len(), 5);
    }

    #[test]
    fn edit_views_opens_settings_at_the_views() {
        let dir = tempfile::tempdir().unwrap();
        let mut rt = home_with_rows(&dir.path().join("config.toml"));
        click(&mut rt, QUEUE_EDIT_VIEWS_KEY);
        settle(&mut rt);
        assert!(rt.state.settings.open);
        assert_eq!(rt.state.settings.section, SettingsSection::QueueViews);
        assert!(rt.find("settings-views-list-rows").is_some());
    }

    #[test]
    fn save_as_view_closes_on_tab_switch_and_respects_snooze_modal_esc_order() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
        let (mut rt, _) = home_window_counting(&cfg_path);

        // Clicking Save as view with empty filter shows a notice; editing filter clears it.
        click(&mut rt, QUEUE_SAVE_VIEW_KEY);
        settle(&mut rt);
        assert!(rt.state.queue.save_view_notice.is_some());
        rt.update(|s, _| s.set_review_queue_filter("ci:passing"));
        settle(&mut rt);
        assert!(rt.state.queue.save_view_notice.is_none());

        // Open Save as view on Needs review, then switch tab: card closes cleanly so another
        // tab's listing can never be copied under the original tab's query.
        click(&mut rt, QUEUE_SAVE_VIEW_KEY);
        settle(&mut rt);
        assert!(rt.state.queue.save_view.is_some());
        rt.update(|s, _| s.select_review_queue_view(4));
        settle(&mut rt);
        assert!(rt.state.queue.save_view.is_none());

        // With both Save as view card AND topmost snooze modal open, Esc dismisses the snooze
        // modal first while keeping Save as view open.
        rt.update(|s, _| s.select_review_queue_view(0));
        settle(&mut rt);
        click(&mut rt, QUEUE_SAVE_VIEW_KEY);
        settle(&mut rt);
        let first_key = rt.state.queue.rows()[0].row.item.key.clone();
        rt.update(|s, _| s.ask_snooze_review_queue_row(&first_key));
        rt.update(|_, tx| tx.focus_when_shown(crate::start_ui::START_PAGE_KEY, false));
        settle(&mut rt);
        assert!(rt.state.queue.snooze.is_some());
        assert!(rt.state.queue.save_view.is_some());

        window_key(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        assert!(
            rt.state.queue.snooze.is_none(),
            "Esc must close topmost snooze modal first"
        );
        assert!(
            rt.state.queue.save_view.is_some(),
            "save_view stays open behind it"
        );

        window_key(&mut rt, Key::Escape, plain());
        settle(&mut rt);
        assert!(rt.state.queue.save_view.is_none());

        // Closing the Home overlay clears any open save_view card and notice.
        click(&mut rt, QUEUE_SAVE_VIEW_KEY);
        settle(&mut rt);
        assert!(rt.state.queue.save_view.is_some());
        rt.update(|s, _| {
            s.start_page_open = true;
            s.close_start_page();
        });
        assert!(rt.state.queue.save_view.is_none());
        assert!(rt.state.queue.save_view_notice.is_none());
    }

    #[test]
    fn save_as_view_copies_listing_before_retain_views_when_source_view_removed_externally() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, "[review_queue]\nenabled = true\n").unwrap();
        let (mut rt, asked) = home_window_counting(&cfg_path);
        let runs = rt.state.queue.runs_started;

        // Open Save as view on Mine (custom search) with a filter.
        rt.update(|s, _| s.select_review_queue_view(4));
        assert_eq!(rt.state.queue.views()[4].0.name, "Mine");
        rt.update(|s, _| s.set_review_queue_filter("-is:draft"));
        settle(&mut rt);
        let shown = shown_keys(&rt);
        assert!(!shown.is_empty());

        click(&mut rt, QUEUE_SAVE_VIEW_KEY);
        settle(&mut rt);
        // Externally remove Mine from config.toml before submitting Save as view.
        let mut ext = glintdiff_core::config::AppConfig::default();
        ext.review_queue.enabled = true;
        ext.review_queue.views = glintdiff_core::review_queue::builtin_views()
            .into_iter()
            .filter(|v| v.name != "Mine")
            .collect();
        glintdiff_core::config_paths::ConfigPaths::for_file(&cfg_path)
            .save(&ext)
            .unwrap();

        rt.update(|s, _| {
            s.queue.save_view_name = rune::TextEdit::new("Mine, ready");
            s.save_view_name_changed();
        });
        click(&mut rt, "start-queue-save-view-save");
        settle(&mut rt);

        assert_eq!(shown_keys(&rt), shown);
        assert_eq!(rt.state.queue.runs_started, runs);
        assert_eq!(asked.load(Ordering::SeqCst), 0);
    }
}

/// The label of the element keyed `key`, or `None` when it is not drawn.
fn activity_label(rt: &Runtime<AppState>, key: &str) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .map(|e| e.label.unwrap_or_default())
}

/// The phases of every looping element drawn: the loader of an indicator.
fn loop_phases(rt: &Runtime<AppState>) -> Vec<f64> {
    rt.elements()
        .into_iter()
        .filter_map(|e| e.loop_phase)
        .collect()
}

#[test]
fn the_status_bar_shows_external_work_until_it_ends() {
    use crate::activity_ui::STATUS_ACTIVITY_KEY;
    use glintdiff_core::thread_actions::{PendingThreadAction, ThreadAction};

    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = runtime(state, true);
    assert_eq!(activity_label(&rt, STATUS_ACTIVITY_KEY), None);
    assert!(rt.state.activities().is_empty());

    rt.update(|s, _| s.mark_external_work_for_scene(true, false));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        activity_label(&rt, STATUS_ACTIVITY_KEY).as_deref(),
        Some("Syncing the pull request and its issues…")
    );

    rt.update(|s, _| {
        s.thread_actions.start(PendingThreadAction {
            thread_id: "PRRT_1".into(),
            action: ThreadAction::Reopen,
        });
        s.mark_external_work_for_scene(false, true);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        activity_label(&rt, STATUS_ACTIVITY_KEY).as_deref(),
        Some("Publishing the review… (+1 more)")
    );
    assert_eq!(
        crate::activity_ui::summary(&rt.state).as_deref(),
        Some("Publishing the review… (+1 more)")
    );

    // The answers are in: nothing is left on screen.
    rt.update(|s, _| {
        s.mark_external_work_for_scene(false, false);
        s.thread_actions = Default::default();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(activity_label(&rt, STATUS_ACTIVITY_KEY), None);
}

#[test]
fn a_sync_that_fails_takes_its_indicator_with_it() {
    use glintdiff_core::worker::WorkerTask;

    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.mark_external_work_for_scene(true, true);
    assert_eq!(state.activities().len(), 2);
    state.apply_worker_error(0, WorkerTask::Sync, "unreachable".into());
    state.apply_worker_error(0, WorkerTask::Publish, "refused".into());
    assert!(state.activities().is_empty());
}

#[test]
fn the_review_queue_heading_counts_the_rows_it_enriches_until_the_run_is_dropped() {
    use crate::activity_ui::{QUEUE_ACTIVITY_KEY, STATUS_ACTIVITY_KEY};

    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    let enriching = SCENES
        .iter()
        .find(|(name, _)| *name == crate::HOME_QUEUE_ENRICHING_SCENE)
        .unwrap()
        .1;
    enriching(&mut state);
    let mut rt = runtime(state, false);
    let said = "Fetching checks and threads on github.com 20/45";
    assert_eq!(
        activity_label(&rt, QUEUE_ACTIVITY_KEY).as_deref(),
        Some(said)
    );
    assert_eq!(
        activity_label(&rt, STATUS_ACTIVITY_KEY).as_deref(),
        Some(said)
    );
    // Counted work draws a ring filled to the share done.
    let ring = rt
        .elements()
        .into_iter()
        .find(|e| {
            e.role == "progressbar"
                && e.label.as_deref() == Some("Fetching checks and threads on github.com")
        })
        .expect("a progress ring");
    assert!(!ring.exiting);

    rt.update(|s, _| s.queue.queue.cancel_refresh());
    rt.frame(1.0 / 60.0);
    assert_eq!(activity_label(&rt, QUEUE_ACTIVITY_KEY), None);
    assert_eq!(activity_label(&rt, STATUS_ACTIVITY_KEY), None);
}

#[test]
fn the_open_pull_request_prompt_says_the_step_and_stopping_clears_it() {
    use crate::activity_ui::OPEN_PR_ACTIVITY_KEY;

    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_pull_request_prompt();
    state.open_pr.fetching = Some("acme/app#128".to_string());
    let mut rt = runtime(state, true);
    assert_eq!(
        activity_label(&rt, OPEN_PR_ACTIVITY_KEY).as_deref(),
        Some("Looking up pull request acme/app#128 at its host…")
    );
    rt.update(|s, _| s.close_open_pull_request());
    rt.frame(1.0 / 60.0);
    assert_eq!(activity_label(&rt, OPEN_PR_ACTIVITY_KEY), None);
    assert!(rt.state.activities().is_empty());
}

/// Lets the gated opening go on from looking the pull request up to fetching it.
static STEP_GATE: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>> =
    std::sync::Mutex::new(None);

/// Stands in for the fetch: looks the pull request up, waits for [`STEP_GATE`], then fetches
/// and answers that it is offline.
fn gated_opening(
    _: &Path,
    reference: glintdiff_core::pull_request::PullRequestRef,
    _: &glintdiff_core::config::AppConfig,
) -> glintdiff_core::pull_request::PullRequestOpening {
    use glintdiff_core::pull_request::{OpenStage, PullRequestOpening};
    let gate = STEP_GATE.lock().unwrap().take().expect("a gate");
    PullRequestOpening::run_staged(reference, OpenStage::LookingUp, move |_, step| {
        let _ = gate.recv();
        step(OpenStage::Fetching);
        let _ = gate.recv();
        Err(glintdiff_core::error::CoreError::PullRequest(
            "offline in this test".to_string(),
        ))
    })
}

#[test]
fn a_new_step_of_the_fetch_wakes_the_window_and_shows_in_the_prompt() {
    use crate::activity_ui::OPEN_PR_ACTIVITY_KEY;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    let wakes = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&wakes);
    state.set_worker_waker(std::sync::Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    }));
    let (go, gate) = std::sync::mpsc::channel();
    *STEP_GATE.lock().unwrap() = Some(gate);
    state.open_pr.starter = gated_opening;
    state.fetch_pull_request_here("acme/app#128".parse().unwrap());
    let mut rt = runtime(state, true);
    rt.poll = Some(crate::poll_state);
    assert_eq!(
        activity_label(&rt, OPEN_PR_ACTIVITY_KEY).as_deref(),
        Some("Looking up pull request acme/app#128 at its host…")
    );
    assert!(!rt.state.poll_open_pull_request(), "nothing new yet");

    let before = wakes.load(Ordering::SeqCst);
    go.send(()).unwrap();
    let started = std::time::Instant::now();
    while wakes.load(Ordering::SeqCst) == before
        || rt.state.open_pr_stage() != Some(glintdiff_core::pull_request::OpenStage::Fetching)
    {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // The new step asked the window for a frame, and the poll of that frame says so.
    assert!(rt.state.poll_open_pull_request());
    rt.frame(1.0 / 60.0);
    assert_eq!(
        activity_label(&rt, OPEN_PR_ACTIVITY_KEY).as_deref(),
        Some("Fetching the commits of pull request acme/app#128…")
    );
    assert!(
        !rt.state.poll_open_pull_request(),
        "the same step is no news"
    );

    // The answer wakes the window too, and its frame ends the indicator.
    let before = wakes.load(Ordering::SeqCst);
    go.send(()).unwrap();
    let started = std::time::Instant::now();
    while wakes.load(Ordering::SeqCst) == before {
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(activity_label(&rt, OPEN_PR_ACTIVITY_KEY), None);
    assert!(rt.state.open_pr.fetching.is_none());
}

#[test]
fn the_pr_tab_says_a_sync_is_on_its_way_instead_of_asking_for_one() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.inspector_open = true;
    state.inspector_tab = crate::InspectorTab::PrAndIssues;
    let mut rt = runtime(state, true);
    assert_eq!(activity_label(&rt, "pr-sync-activity"), None);
    rt.update(|s, _| s.mark_external_work_for_scene(true, false));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        activity_label(&rt, "pr-sync-activity").as_deref(),
        Some("Syncing the pull request and its issues…")
    );
}

#[test]
fn a_stopped_worker_ends_the_switch_to_a_fetched_pull_request() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.open_pull_request_prompt();
    // Fetched, and waiting for the worker to switch the review: no fetch thread is left.
    state.open_pr.fetching = Some("acme/app#128".to_string());
    assert!(!state.activities().is_empty());
    state.worker_stopped(None);
    assert!(state.open_pr.fetching.is_none());
    assert!(state.activities().is_empty());
}

#[test]
fn the_loader_turns_with_animations_on_and_stands_still_with_them_off() {
    let fx = create_fixture();
    for (mode, moves) in [
        (glintdiff_core::config::AnimationMode::On, true),
        (glintdiff_core::config::AnimationMode::Off, false),
    ] {
        let mut state = AppState::from_config(fx.config.clone(), false);
        state.app_config.ui.animations.mode = mode;
        state.mark_external_work_for_scene(true, false);
        let mut rt = runtime(state, true);
        rt.frame(0.1);
        let before = loop_phases(&rt);
        assert!(!before.is_empty(), "the loader is drawn ({mode:?})");
        rt.frame(0.3);
        let after = loop_phases(&rt);
        assert_eq!(
            before != after,
            moves,
            "{mode:?}: {before:?} then {after:?}"
        );
    }
}

#[test]
fn resting_on_an_issue_link_shows_its_card_and_esc_or_leaving_takes_it_down() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    let setup = SCENES
        .iter()
        .find(|(scene, _)| *scene == "issues")
        .expect("the issues scene")
        .1;
    rt.update(|s, _| setup(s));
    rt.frame(1.0 / 60.0);

    // `#37` was fetched by the review's sync: its card shows at once, with no request.
    let (x, y) = rt
        .find("https://github.com/acme/widgets/issues/37")
        .expect("the #37 link is drawn");
    rt.pointer_move(x, y);
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.link_card_hovered());
    assert_eq!(
        text_of_key(&rt, "link-card-heading"),
        "Issue · acme/widgets#37"
    );
    assert_eq!(
        text_of_key(&rt, "link-card-title"),
        "Redirect loop on an expired session"
    );
    assert!(text_of_key(&rt, "link-card-url").contains("/acme/widgets/issues/37"));
    assert!(rt.state.link_card.fetches.is_empty());

    // `Esc` takes it down before it does anything else.
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.link_card_hovered());
    assert!(rt.find(crate::link_card_ui::LINK_CARD_KEY).is_none());

    // A link nothing is known about shows no card before the dwell, and asks nothing yet.
    // The backend that cannot fetch a card keeps a slow frame from sending a real request.
    rt.update(|s, _| {
        s.app_config.github.backend = glintdiff_core::config::GitHubBackend::Mcp;
    });
    rt.pointer_move(1.0, 1.0);
    rt.frame(1.0 / 60.0);
    let (x, y) = rt
        .find("https://github.com/acme/platform/issues/12")
        .expect("the acme/platform#12 link is drawn");
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.link_card_hovered());
    assert!(rt.find(crate::link_card_ui::LINK_CARD_KEY).is_none());
    assert!(rt.state.link_card.fetches.is_empty());

    // Leaving the link ends it.
    rt.pointer_leave();
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.link_card_hovered());
}

#[test]
fn the_card_scenes_show_each_state_of_a_card() {
    let fx = create_fixture();
    for (scene, heading, expected) in [
        (
            "link-card-pr",
            "Pull request · acme/platform#12",
            "Share the session refresh with the gateway",
        ),
        (
            "link-card-loading",
            "Issue or pull request · acme/platform#12",
            "Loading details…",
        ),
        (
            "link-card-offline",
            "Issue · PROJ-1180",
            "Jira could not be reached: offline?",
        ),
    ] {
        let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
        let setup = SCENES
            .iter()
            .find(|(name, _)| *name == scene)
            .expect("the scene")
            .1;
        rt.update(|s, _| setup(s));
        rt.frame(1.0 / 60.0);
        assert_eq!(text_of_key(&rt, "link-card-heading"), heading, "{scene}");
        assert!(drawn_text(&rt).contains(expected), "{scene}");
    }
}

// ---------------------------------------------------------------------------------------------
// Worktrees: the badge, the switcher, switching, comparing, and the question before a switch
// that would lose text.
// ---------------------------------------------------------------------------------------------

/// The fixture repository with a second, linked worktree on branch `feat/linked`, next to it.
fn create_worktree_fixture() -> Fixture {
    let fx = create_fixture();
    let repo = fx.config.repo_path.clone();
    let linked = fx._dir.path().join("linked");
    let out = Command::new("git")
        .args([
            "worktree",
            "add",
            "-b",
            "feat/linked",
            linked.to_str().unwrap(),
        ])
        .current_dir(&repo)
        .env("GIT_AUTHOR_NAME", "Reviewer")
        .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
        .env("GIT_COMMITTER_NAME", "Reviewer")
        .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git worktree add failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    fx
}

#[test]
fn the_worktree_scene_shows_the_switcher_with_branches_glances_and_broken_worktrees() {
    let fx = create_fixture();
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    let setup = SCENES
        .iter()
        .find(|(scene, _)| *scene == "worktrees")
        .expect("the worktrees scene")
        .1;
    rt.update(|s, _| setup(s));
    settle(&mut rt);
    assert!(rt.find(crate::worktree_ui::WORKTREE_DIALOG_KEY).is_some());
    let drawn = drawn_text(&rt);
    for expected in [
        "Worktree Switcher",
        "feat/review-queue",
        "12 files marked reviewed",
        "PROJ-1234",
        "prunable",
        "external disk",
    ] {
        assert!(drawn.contains(expected), "{expected:?} in\n{drawn}");
    }
}

#[test]
fn the_badge_shows_only_with_linked_worktrees_and_gw_or_the_palette_opens_the_switcher() {
    let fx = create_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    // One worktree: no badge, and nothing to switch to.
    assert!(rt.state.worktree_badge().is_none());
    assert!(rt.find("toolbar-worktree-badge").is_none());

    rt.update(|s, _| s.worktrees = glintdiff_core::refs::sample_worktrees());
    rt.frame(0.0);
    assert!(rt.find("toolbar-worktree-badge").is_some());
    assert_eq!(
        rt.state.worktree_badge().as_deref(),
        Some("wt:acme-platform")
    );

    // `gw`, through the window's own key routing and `g` chord.
    window_key(&mut rt, Key::Text("g".into()), plain());
    window_key(&mut rt, Key::Text("w".into()), plain());
    assert!(rt.state.worktree_ui.open);
    assert!(rt.find(crate::worktree_ui::WORKTREE_DIALOG_KEY).is_some());
    window_key(&mut rt, Key::Escape, plain());
    assert!(!rt.state.worktree_ui.open);

    // `Ctrl-W` is not the binding any more.
    window_key(
        &mut rt,
        Key::Text("w".into()),
        Mods {
            ctrl: true,
            ..Default::default()
        },
    );
    assert!(!rt.state.worktree_ui.open);

    // The palette's entry opens it too.
    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::SwitchWorktree));
    assert!(rt.state.worktree_ui.open);
}

#[test]
fn switching_to_a_linked_worktree_opens_its_repository_in_place() {
    let fx = create_worktree_fixture();
    let linked = std::fs::canonicalize(fx._dir.path().join("linked")).unwrap();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    assert_eq!(rt.state.worktrees.len(), 2, "{:?}", rt.state.worktrees);

    // `gw`, down to the linked worktree, `Enter`.
    window_key(&mut rt, Key::Text("g".into()), plain());
    window_key(&mut rt, Key::Text("w".into()), plain());
    window_key(&mut rt, Key::Text("j".into()), plain());
    window_key(&mut rt, Key::Text("k".into()), plain());
    window_key(&mut rt, Key::Text("j".into()), plain());
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    let workdir = rt
        .state
        .workspace
        .as_ref()
        .map(|ws| ws.git.workdir().to_path_buf())
        .expect("a repository is open");
    assert_eq!(std::fs::canonicalize(&workdir).unwrap(), linked);
    assert!(
        rt.state
            .current_worktree()
            .is_some_and(|worktree| worktree.name == "linked"),
        "{:?}",
        rt.state.worktrees
    );
}

#[test]
fn comparing_a_linked_worktree_shows_its_branch_in_a_review_of_its_own() {
    let fx = create_worktree_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    let before = rt
        .state
        .workspace
        .as_ref()
        .map(|ws| ws.session.id)
        .expect("a review is open");

    window_key(&mut rt, Key::Text("g".into()), plain());
    window_key(&mut rt, Key::Text("w".into()), plain());
    window_key(&mut rt, Key::Text("j".into()), plain());
    window_key(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    assert!(!rt.state.worktree_ui.open);
    let DiffTarget::Range { head, name, .. } = &rt.state.config.target else {
        panic!("expected a range review, got {:?}", rt.state.config.target);
    };
    assert_eq!(head, "feat/linked");
    assert_eq!(name.as_deref(), Some("feat/linked (worktree linked)"));
    assert!(!rt.state.config.target.is_checked_out());
    let ws = rt.state.workspace.as_ref().expect("the comparison is open");
    assert_eq!(ws.context.branch_name, "feat/linked (worktree linked)");
    assert_ne!(ws.session.id, before, "a session of its own");
    // What the review shows is the other branch, not the checked-out one.
    assert_eq!(ws.context.head_oid, rt.state.worktrees[1].head_oid);
}

#[test]
fn y_and_e_of_the_switcher_act_through_the_window() {
    let fx = create_worktree_fixture();
    let linked = fx._dir.path().join("linked");
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    rt.update(|s, _| {
        s.app_config.editor.command = Some("glintdiff-no-such-editor {path}".to_string());
    });
    window_key(&mut rt, Key::Text("g".into()), plain());
    window_key(&mut rt, Key::Text("w".into()), plain());
    window_key(&mut rt, Key::Text("j".into()), plain());
    window_key(&mut rt, Key::Text("y".into()), plain());
    assert!(
        rt.state
            .status_message
            .as_deref()
            .is_some_and(|said| said.starts_with("Copied ")),
        "{:?}",
        rt.state.status_message
    );
    window_key(&mut rt, Key::Text("e".into()), plain());
    assert!(
        rt.state
            .status_message
            .as_deref()
            .is_some_and(|said| said.starts_with("Failed to launch ")),
        "{:?}",
        rt.state.status_message
    );
    assert!(linked.is_dir());
}

#[test]
fn a_listing_keeps_the_selection_by_worktree_id() {
    let fx = create_fixture();
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    settle(&mut rt);
    rt.update(|s, _| {
        s.worktrees = glintdiff_core::refs::sample_worktrees();
        s.worktree_ui.open = true;
        s.worktree_ui.selected = 2;
        s.apply_worktrees(1, glintdiff_core::refs::sample_worktrees(), None);
        assert_eq!(s.worktree_ui.selected, 2, "the cursor did not move");
        // A listing that no longer holds that worktree falls back to the current one.
        let mut fewer = glintdiff_core::refs::sample_worktrees();
        fewer.remove(2);
        s.apply_worktrees(2, fewer, None);
        assert_eq!(
            s.worktree_ui.selected, 0,
            "the current worktree is the fallback"
        );
    });
}

#[test]
fn switching_worktrees_asks_before_it_gives_up_a_comment_being_written() {
    let fx = create_worktree_fixture();
    let repo = std::fs::canonicalize(&fx.config.repo_path).unwrap();
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    settle(&mut rt);
    let index = rt
        .state
        .worktrees
        .iter()
        .position(|worktree| !worktree.is_main)
        .expect("the linked worktree");
    rt.update(|s, _| {
        s.composer_open = true;
        s.composer_body = rune::TextEdit::new("a comment not yet stored");
        s.worktree_ui.open = true;
        s.worktree_ui.selected = index;
        s.switch_selected_worktree();
    });
    settle(&mut rt);
    assert!(rt.state.switch_awaits_answer());
    assert!(rt.state.composer_open);
    assert_eq!(rt.state.worktrees.len(), 2, "nothing was switched");
    let workdir = rt
        .state
        .workspace
        .as_ref()
        .map(|ws| std::fs::canonicalize(ws.git.workdir()).unwrap())
        .expect("a repository is open");
    assert_eq!(workdir, repo, "the worktree on screen did not change");
}

#[test]
fn a_comparison_over_unsent_text_asks_first_and_discard_applies_it() {
    let fx = create_worktree_fixture();
    let mut rt = window_runtime(AppState::from_config(fx.config.clone(), false));
    settle(&mut rt);
    let before = rt.state.config.target.clone();
    rt.update(|s, _| {
        s.assistant_input = rune::TextEdit::new("a question not yet sent");
    });

    window_key(&mut rt, Key::Text("g".into()), plain());
    window_key(&mut rt, Key::Text("w".into()), plain());
    window_key(&mut rt, Key::Text("j".into()), plain());
    window_key(&mut rt, Key::Text("c".into()), plain());
    assert!(rt.state.switch_awaits_answer());
    assert_eq!(rt.state.config.target, before, "nothing was switched yet");

    // `Tab` picks "Discard and compare"; `Enter` goes on.
    window_key(&mut rt, Key::Tab, plain());
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(!rt.state.switch_awaits_answer());
    assert!(
        rt.state.assistant_input.text.is_empty(),
        "the draft went with the review"
    );
    assert!(matches!(rt.state.config.target, DiffTarget::Range { .. }));
}

#[test]
fn worktree_rows_are_keyed_and_truncated_by_worktree() {
    let fx = create_fixture();
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    settle(&mut rt);
    let mut rows = glintdiff_core::refs::sample_worktrees();
    rows[2].name = "a-worktree-with-a-name-that-is-far-too-long-for-its-column".to_string();
    rows[2].head_branch = Some("feat/a-branch-name-that-is-far-too-long-for-its-column".into());
    rows[2].is_locked = true;
    rows[2].lock_reason = Some("an external disk whose reason is far too long for the row".into());
    rt.update(|s, _| {
        s.worktrees = rows;
        s.worktree_ui.open = true;
        s.worktree_ui.selected = 2;
    });
    settle(&mut rt);
    let keys = built_keys(&rt, "worktree-row-");
    assert!(
        keys.iter()
            .any(|key| key == "worktree-row-linked:PROJ-1234"),
        "{keys:?}"
    );
    assert!(rt.find("worktree-glance-linked:review-queue").is_some());

    // The issue key keeps its room in the row: its rect lies inside the row's.
    let row = rect_of_key(&rt, "worktree-row-linked:PROJ-1234");
    let key = rect_of_key(&rt, "worktree-key-linked:PROJ-1234-PROJ-1234");
    assert!(
        key[0] >= row[0]
            && key[0] + key[2] <= row[0] + row[2]
            && key[1] >= row[1]
            && key[1] + key[3] <= row[1] + row[3],
        "key {key:?} not inside row {row:?}"
    );
}

#[test]
fn a_linked_worktree_folder_named_main_has_its_own_row_and_glance_keys() {
    let fx = create_fixture();
    let mut rt = runtime(AppState::from_config(fx.config.clone(), false), true);
    settle(&mut rt);
    let mut rows = glintdiff_core::refs::sample_worktrees();
    rows[1].id = "main".to_string();
    rows[1].name = "main".to_string();
    rt.update(|s, _| {
        s.worktrees = rows;
        s.worktree_ui.open = true;
        s.worktree_ui.selected = 0;
    });
    settle(&mut rt);
    assert!(rt.find("worktree-row-main").is_some());
    assert!(rt.find("worktree-row-linked:main").is_some());
    assert!(rt.find("worktree-glance-main").is_some());
    assert!(rt.find("worktree-glance-linked:main").is_some());

    let row = rect_of_key(&rt, "worktree-row-linked:main");
    rt.pointer_down(row[0] + 4.0, row[1] + 4.0);
    rt.pointer_up(row[0] + 4.0, row[1] + 4.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.worktree_ui.selected, 1,
        "the linked row was clicked"
    );
}

#[test]
fn backslash_and_gv_toggle_repo_view_and_keep_each_views_tab() {
    let fx = create_fixture();
    let state = background_state(&fx);
    assert_eq!(state.view(), WorkspaceView::Review);
    let mut rt = window_runtime(state);

    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Repo);
    assert_eq!(rt.state.nav_scope, crate::NavScope::AllFiles);
    assert_eq!(rt.state.inspector_tab, InspectorTab::AstSymbols);

    rt.update(|s, _| s.inspector_tab = InspectorTab::FileInfo);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("v".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Review);
    assert_eq!(rt.state.nav_scope, crate::NavScope::Changed);
    assert_eq!(rt.state.inspector_tab, InspectorTab::Comments);

    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.inspector_tab, InspectorTab::FileInfo);
    // `4` is no tab in Repo View; `1` is AST Symbols.
    press(&mut rt, Key::Text("4".into()), plain());
    assert_eq!(rt.state.inspector_tab, InspectorTab::FileInfo);
    press(&mut rt, Key::Text("1".into()), plain());
    assert_eq!(rt.state.inspector_tab, InspectorTab::AstSymbols);
}

#[test]
fn repo_commits_lists_the_log_filters_it_and_opens_a_commit_in_review() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);

    // `gc` shows the commits of the review's head.
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Repo);
    assert!(rt.state.history.is_commits());
    assert!(!rt.state.history.log.is_empty());

    // `Enter` opens the commit in the inspector.
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(rt.state.history.inspector.is_some());

    // Its action row reviews the commit.
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Review);
    assert!(matches!(
        rt.state.config.target,
        glintdiff_core::git::DiffTarget::SingleCommit { .. }
    ));

    // `Enter` on a file row opens that file's diff in Review View.
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    let at = rt
        .state
        .history
        .inspector
        .as_ref()
        .and_then(|inspector| {
            inspector
                .rows
                .iter()
                .position(|row| matches!(row, crate::history_ui::InspectorRow::File(0)))
        })
        .expect("a file row");
    rt.update(|s, _| {
        if let Some(inspector) = s.history.inspector.as_mut() {
            inspector.cursor = at;
        }
    });
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Review);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/pricing.rs"));
    assert_eq!(rt.state.main_view_mode, MainViewMode::Diff);

    // The filter narrows the log by message.
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    press(&mut rt, Key::Text("f".into()), plain());
    settle(&mut rt);
    assert!(field_has_focus(&rt, crate::history_ui::COMMIT_FILTER_KEY));
    text_key(&mut rt, "clamp");
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.history.log.len(), 1);
    assert!(
        rt.state
            .history
            .log
            .get(0)
            .is_some_and(|entry| entry.subject.contains("clamp"))
    );
}

#[test]
fn a_reload_keeps_the_commit_pages_and_the_cursor_in_the_window() {
    let fx = long_history_fixture(220);
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.history.log.len(), 200);

    // `G` is the load-more row; `Enter` appends the next page.
    press(&mut rt, Key::Text("G".into()), plain());
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.history.log.len(), 220);

    // Deep in the list, `r` keeps every page and the row the reader is on.
    press(&mut rt, Key::Text("G".into()), plain());
    settle(&mut rt);
    let oid = rt
        .state
        .history
        .log
        .get(rt.state.history.cursor)
        .map(|entry| entry.oid.clone())
        .expect("a row under the cursor");
    press(&mut rt, Key::Text("r".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.history.log.len(), 220);
    assert_eq!(
        rt.state
            .history
            .log
            .get(rt.state.history.cursor)
            .map(|entry| entry.oid.clone()),
        Some(oid)
    );
}

#[test]
fn a_file_history_error_clears_its_own_loading() {
    use glintdiff_core::history::FileHistory;
    use glintdiff_core::worker::WorkerTask;

    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.history.file = Some(FileHistory::new("src/pricing.rs"));
    state.history.file.as_mut().unwrap().loading = true;
    state.history.file_seq = 7;
    state.history.log.loading = true;
    state.apply_worker_error(7, WorkerTask::FileHistory, "no".into());
    assert!(!state.history.file.as_ref().unwrap().loading);
    assert!(
        state
            .status_message
            .as_deref()
            .unwrap_or_default()
            .contains("File history"),
        "{:?}",
        state.status_message
    );
    // A file history's failure does not touch the log's page.
    assert!(state.history.log.loading);

    // An answer for another sequence is dropped.
    state.history.file.as_mut().unwrap().loading = true;
    state.history.file_seq = 9;
    state.apply_worker_error(7, WorkerTask::FileHistory, "late".into());
    assert!(state.history.file.as_ref().unwrap().loading);
}

#[test]
fn a_press_on_the_load_more_row_appends_to_the_file_history() {
    let fx = long_history_fixture(220);
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.history.log.len(), 200);

    // `H` lists the file's history: 220 commits touch it, 50 a page.
    press(&mut rt, Key::Text("H".into()), plain());
    settle(&mut rt);
    let file = rt.state.history.file.as_ref().expect("the file's history");
    assert_eq!(file.len(), 50);
    assert!(file.can_load_more());

    // A press on the row does what `Enter` does: the file's history gains a page, the log
    // keeps its own.
    click_shown(&mut rt, "commit-more");
    settle(&mut rt);
    let file = rt.state.history.file.as_ref().expect("the file's history");
    assert_eq!(file.len(), 100);
    assert_eq!(rt.state.history.log.len(), 200);
}

#[test]
fn opening_another_file_from_the_inspector_loads_it_in_the_window() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    settle(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/pricing.rs"));

    // The commit changes `tests/pricing_test.rs` too: its row opens that file.
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    let at = rt
        .state
        .history
        .inspector
        .as_ref()
        .and_then(|inspector| {
            inspector.rows.iter().position(|row| match row {
                crate::history_ui::InspectorRow::File(index) => {
                    inspector.detail.files[*index].path == "tests/pricing_test.rs"
                }
                _ => false,
            })
        })
        .expect("the test file's row");
    rt.update(|s, _| {
        if let Some(inspector) = s.history.inspector.as_mut() {
            inspector.cursor = at;
        }
    });
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);

    assert_eq!(
        rt.state.selected_path.as_deref(),
        Some("tests/pricing_test.rs")
    );
    assert_eq!(
        rt.state.focused.as_ref().map(|f| f.stat.path.as_str()),
        Some("tests/pricing_test.rs"),
        "the file that loaded is the one the row named"
    );
}

#[test]
fn a_late_commit_detail_does_not_reopen_a_closed_inspector_in_the_window() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    let detail = rt.state.history.inspector.as_ref().unwrap().detail.clone();
    let seq = rt.state.history.inspector_seq;
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(rt.state.history.inspector.is_none());
    rt.update(|s, _| {
        s.apply_history_resp(crate::worker::WorkerResp::CommitDetailLoaded {
            seq,
            detail: Box::new(detail),
        });
    });
    assert!(rt.state.history.inspector.is_none());
}

#[test]
fn the_file_history_has_its_own_sequence_in_the_window() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    // A log answer and a file answer both carry their own sequence number.
    let page = glintdiff_core::history::CommitLogPage::default();
    rt.update(|s, _| {
        let seq = s.history.log_seq;
        s.apply_history_resp(crate::worker::WorkerResp::CommitLogLoaded {
            seq,
            append: false,
            query: Box::new(s.history.log.query.clone()),
            page: Box::new(page),
        });
    });
    assert!(!rt.state.history.log.loading);
    rt.update(|s, _| {
        s.show_file_history();
    });
    settle(&mut rt);
    assert!(rt.state.history.file_seq > 0);
    assert!(rt.state.history.file.is_some());
}

#[test]
fn commit_rows_and_pills_fit_the_default_navigator() {
    use glintdiff_core::history::{CommitLogEntry, RefDecoration, RefKind};
    use glintdiff_core::references::{Reference, ReferenceKind};
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    let oid = "0123456789abcdef0123456789abcdef01234567".to_string();
    let long_ref = "a-very-long-branch-name-that-would-otherwise-clip-the-pills";
    rt.update(|s, _| {
        s.history.log.entries = vec![CommitLogEntry {
            oid: oid.clone(),
            short_oid: "01234567".into(),
            author_name: "A".into(),
            author_email: "a@example.com".into(),
            authored_at: 0,
            subject: "A commit with a pull request and a long branch name".into(),
            parents: Vec::new(),
            refs: vec![RefDecoration {
                name: long_ref.into(),
                kind: RefKind::LocalBranch,
            }],
            pull_request: Some(Reference {
                key: "#123".into(),
                url: Some("https://example.com/pull/123".into()),
                kind: ReferenceKind::GitHub,
            }),
        }];
        s.history.version += 1;
        s.history.cursor = 0;
    });
    settle(&mut rt);
    let nav = rt
        .presented(crate::focus_ui::NAV_PANE_KEY)
        .expect("the navigator")
        .0;
    let inside = |key: &str| {
        let rect = rt
            .presented(key)
            .unwrap_or_else(|| panic!("{key} is drawn"))
            .0;
        rect[0] >= nav[0] - 0.5 && rect[0] + rect[2] <= nav[0] + nav[2] + 0.5
    };
    for key in [
        "hist-commits",
        "hist-merges",
        "hist-file",
        "hist-scope",
        &format!("commit-pr-{oid}"),
    ] {
        assert!(inside(key), "{key} lies inside the navigator");
    }
}

#[test]
fn the_load_more_row_can_be_pressed_in_the_window() {
    use glintdiff_core::history::{CommitLogEntry, HistoryCursor};
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| {
        s.history.log.entries = (0..200)
            .map(|i| CommitLogEntry {
                oid: format!("{i:040x}"),
                short_oid: format!("{i:08x}"),
                author_name: "A".to_string(),
                author_email: "a@example.com".to_string(),
                authored_at: 0,
                subject: format!("Commit {i}"),
                parents: Vec::new(),
                refs: Vec::new(),
                pull_request: None,
            })
            .collect();
        s.history.log.next = Some(HistoryCursor {
            skip: 200,
            ..HistoryCursor::default()
        });
        s.history.log.truncated = false;
        s.history.cursor = s.history.len() - 1;
        s.history.version += 1;
    });
    rt.update(|_, tx| {
        tx.scroll_into_view_in(crate::focus_ui::NAV_SCROLL_KEY, "commit-more".to_string());
    });
    settle(&mut rt);
    let rect = rt
        .presented("commit-more")
        .expect("the load-more row is drawn")
        .0;
    let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    // The page was asked for and answered: no cursor is left after the last page.
    assert!(rt.state.history.log.next.is_none());
    assert!(!rt.state.history.log.loading);
}

#[test]
fn changing_the_filter_twice_leaves_no_rows_of_the_old_one() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    assert!(!rt.state.history.log.is_empty());
    // Two applied filters in a row: the second drops the first's rows and cursor at once.
    rt.update(|s, _| {
        s.history.filter.text = "clamp".into();
        s.apply_commit_filter();
        s.history.filter.text = "initial".into();
        s.apply_commit_filter();
    });
    settle(&mut rt);
    assert_eq!(rt.state.history.log.len(), 1);
    assert!(
        rt.state
            .history
            .log
            .get(0)
            .is_some_and(|entry| entry.subject.contains("initial")),
        "the first filter's page was not appended"
    );
}

#[test]
fn the_file_info_history_action_opens_the_file_history_in_the_window() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file("src/pricing.rs", true));
    settle(&mut rt);
    press(&mut rt, Key::Text("2".into()), plain());
    settle(&mut rt);
    let at = rt
        .state
        .file_info
        .iter()
        .position(|row| row.file_history)
        .expect("the history action");
    rt.update(|s, _| s.file_info_cursor = at);
    for _ in 0..3 {
        if rt.state.focused_pane() == FocusPane::Inspector {
            break;
        }
        press(&mut rt, Key::Tab, plain());
        settle(&mut rt);
    }
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(rt.state.history.is_commits());
    assert!(rt.state.history.file_only());
    assert_eq!(
        rt.state
            .history
            .file
            .as_ref()
            .map(|history| history.path.as_str()),
        Some("src/pricing.rs")
    );
}

#[test]
fn repo_file_info_opens_a_recent_commit_and_the_inspector_owns_the_keys() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file("src/pricing.rs", true));
    settle(&mut rt);
    press(&mut rt, Key::Text("2".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.inspector_tab, InspectorTab::FileInfo);
    let row = rt
        .state
        .file_info
        .iter()
        .position(|row| row.commit.is_some())
        .expect("a recent commit row");
    rt.update(|s, _| s.file_info_cursor = row);
    for _ in 0..3 {
        if rt.state.focused_pane() == FocusPane::Inspector {
            break;
        }
        press(&mut rt, Key::Tab, plain());
        settle(&mut rt);
    }
    assert_eq!(rt.state.focused_pane(), FocusPane::Inspector);

    // Enter on the recent commit opens it in the inspector, which has the keyboard.
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(rt.state.history.inspector.is_some());
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    // `j` moves the inspector, `gg` goes to its action row, Enter reviews the commit.
    press(&mut rt, Key::Text("j".into()), plain());
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("g".into()), plain());
    settle(&mut rt);
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Review);
    assert!(matches!(
        rt.state.config.target,
        glintdiff_core::git::DiffTarget::SingleCommit { .. }
    ));

    // Esc closes an inspector, whatever the navigator shows.
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(rt.state.history.inspector.is_some());
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert!(rt.state.history.inspector.is_none());
}

#[test]
fn commit_filter_keys_belong_to_the_navigator_in_the_window() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    press(&mut rt, Key::Text("a".into()), plain());
    settle(&mut rt);
    assert_eq!(
        rt.state.history.log.query.scope,
        glintdiff_core::history::CommitScope::AllBranches
    );
    press(&mut rt, Key::Text("m".into()), plain());
    settle(&mut rt);
    assert!(rt.state.history.log.query.hide_merges);
    // With the main pane focused the same keys are not taken.
    press(&mut rt, Key::Tab, plain());
    settle(&mut rt);
    assert_eq!(rt.state.focused_pane(), FocusPane::Diff);
    let merges = rt.state.history.log.query.hide_merges;
    let scope = rt.state.history.log.query.scope.clone();
    press(&mut rt, Key::Text("m".into()), plain());
    press(&mut rt, Key::Text("a".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.history.log.query.hide_merges, merges);
    assert_eq!(rt.state.history.log.query.scope, scope);
}

#[test]
fn repo_commits_scrolls_the_cursor_into_view_with_g() {
    use glintdiff_core::history::CommitLogEntry;
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| {
        s.history.log.entries = (0..201)
            .map(|i| CommitLogEntry {
                oid: format!("{i:040x}"),
                short_oid: format!("{i:08x}"),
                author_name: "A".to_string(),
                author_email: "a@example.com".to_string(),
                authored_at: 0,
                subject: format!("Commit {i}"),
                parents: Vec::new(),
                refs: Vec::new(),
                pull_request: None,
            })
            .collect();
        s.history.log.loading = false;
        s.history.log.next = None;
        s.history.log.truncated = false;
        s.history.cursor = 0;
        s.history.version += 1;
    });
    settle(&mut rt);
    press(&mut rt, Key::Text("G".into()), plain());
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.history.cursor, 200);
    assert!(
        rt.state.history.list_in_view.contains(&200),
        "{:?}",
        rt.state.history.list_in_view
    );
}

#[test]
fn a_commit_page_for_another_filter_is_dropped_by_the_window() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    let before = rt.state.history.log.len();
    let old_query = rt.state.history.log.query.clone();
    let page = glintdiff_core::history::CommitLogPage::default();
    rt.update(|s, _| {
        s.history.log.query.text = "nothing matches this".to_string();
        s.history.log_seq += 1;
        let seq = s.history.log_seq;
        s.apply_history_resp(crate::worker::WorkerResp::CommitLogLoaded {
            seq,
            append: true,
            query: Box::new(old_query),
            page: Box::new(page),
        });
    });
    assert_eq!(rt.state.history.log.len(), before);
}

#[test]
fn the_commit_filter_applies_on_escape_in_the_window() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("c".into()), plain());
    settle(&mut rt);
    press(&mut rt, Key::Text("f".into()), plain());
    settle(&mut rt);
    text_key(&mut rt, "clamp");
    press(&mut rt, Key::Escape, plain());
    settle(&mut rt);
    assert_eq!(rt.state.history.log.query.text, "clamp");
    assert_eq!(rt.state.history.log.len(), 1);
}

#[test]
fn repo_file_info_shows_the_dossier_of_the_file_in_the_pane() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file("src/pricing.rs", true));
    settle(&mut rt);

    press(&mut rt, Key::Text("2".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.inspector_tab, InspectorTab::FileInfo);
    let dossier = rt.state.file_dossier.dossier.as_ref().expect("the dossier");
    assert_eq!(dossier.path, "src/pricing.rs");
    assert!(rt.find("tab-file-info").is_some());
    assert!(rt.state.file_info.iter().any(|row| row.commit.is_some()));
}

#[test]
fn repo_view_source_shows_the_gutter_and_d_opens_the_line_in_review() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file("src/pricing.rs", true));
    settle(&mut rt);

    assert_eq!(
        rt.state.source_view.as_ref().map(|view| view.path.as_str()),
        Some("src/pricing.rs")
    );
    let gutter = rt
        .state
        .source_gutter
        .as_ref()
        .expect("a gutter for a changed file");
    assert_eq!(
        gutter.at(2).map(|line| line.change),
        Some(glintdiff_core::workspace_view::SourceGutterChange::Modified)
    );
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, 2, None)));
    press(&mut rt, Key::Text("D".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Review);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Diff);
    assert_eq!(rt.state.selected_path.as_deref(), Some("src/pricing.rs"));
    assert_eq!(
        rt.state.active_diff_cursor.map(|(_, line, _)| line),
        Some(2),
        "D lands on the source line"
    );
}

/// The clock the blame tests read ages against, so a run on another day reads the same words.
const BLAME_NOW: i64 = 1_796_600_000;

/// Repo View's Source view of `src/pricing.rs`, as a window has it.
fn repo_source_rt(fx: &Fixture) -> Runtime<AppState> {
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file(PRICING, true));
    settle(&mut rt);
    rt.state.blame.now = Some(BLAME_NOW);
    rt.state.active_diff_cursor = Some((DiffSide::New, 2, None));
    rt
}

#[test]
fn b_shows_the_blame_gutter_in_repo_source_and_review_view_draws_none() {
    let fx = create_fixture();
    let mut rt = repo_source_rt(&fx);

    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    assert!(rt.state.blame.shown);
    let file = rt.state.blame.file.as_ref().expect("the lines are read");
    let commit = file
        .at(2)
        .and_then(|line| line.commit.as_ref())
        .expect("line 2 was changed by the feature commit")
        .clone();
    assert_eq!(commit.subject, "feat: clamp discount percentage");
    assert!(
        rt.find("btn-source-blame").is_some(),
        "the header button is there"
    );
    assert!(rt.find("blame-strip").is_some(), "the strip is there");

    // Review View draws none of it, and `B` there changes nothing.
    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Review);
    assert!(rt.find("blame-strip").is_none());
    assert!(rt.find("btn-source-blame").is_none());
    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    assert!(rt.state.blame.shown, "Review View's B means nothing");
    assert!(rt.find("blame-strip").is_none());
}

#[test]
fn gb_opens_the_cursor_lines_commit() {
    let fx = create_fixture();
    let mut rt = repo_source_rt(&fx);
    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    let commit = rt
        .state
        .blame
        .file
        .as_ref()
        .and_then(|file| file.at(2))
        .and_then(|line| line.commit.as_ref())
        .cloned()
        .expect("line 2's commit");

    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("b".into()), plain());
    settle(&mut rt);
    assert_eq!(
        rt.state
            .history
            .inspector
            .as_ref()
            .map(|inspector| inspector.detail.oid.as_str()),
        Some(commit.oid.as_str())
    );
}

#[test]
fn enter_on_a_blamed_line_opens_its_commit() {
    let fx = create_fixture();
    let mut rt = repo_source_rt(&fx);
    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    let commit = rt
        .state
        .blame
        .file
        .as_ref()
        .and_then(|file| file.at(2))
        .and_then(|line| line.commit.as_ref())
        .cloned()
        .expect("line 2's commit");

    rt.update(|s, _| s.focus = FocusPane::Diff);
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(
        rt.state
            .history
            .inspector
            .as_ref()
            .map(|inspector| inspector.detail.oid.as_str()),
        Some(commit.oid.as_str())
    );
}

#[test]
fn gp_blames_the_parents_version_and_ctrl_o_comes_back() {
    let fx = create_fixture();
    let mut rt = repo_source_rt(&fx);
    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    let parent = rt
        .state
        .blame
        .file
        .as_ref()
        .and_then(|file| file.parent_target(2))
        .expect("a parent")
        .rev;

    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("p".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.source_rev.as_deref(), Some(parent.as_str()));
    assert_eq!(
        rt.state.blame.file.as_ref().map(|file| file.rev.as_str()),
        Some(parent.as_str())
    );
    rt.update(|s, _| s.jump_back(None));
    settle(&mut rt);
    assert_eq!(rt.state.source_rev, None);
}

#[test]
fn enter_does_not_replace_an_open_commit_inspector() {
    let fx = create_fixture();
    let mut rt = repo_source_rt(&fx);
    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("b".into()), plain());
    settle(&mut rt);
    let opened = rt
        .state
        .history
        .inspector
        .as_ref()
        .map(|inspector| inspector.detail.oid.clone())
        .expect("gb opens the inspector");

    rt.update(|s, _| s.focus = FocusPane::Diff);
    press(&mut rt, Key::Text("j".into()), plain());
    press(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert_eq!(
        rt.state
            .history
            .inspector
            .as_ref()
            .map(|inspector| inspector.detail.oid.as_str()),
        Some(opened.as_str()),
        "the inspector keeps the commit it was opened on"
    );
}

#[test]
fn gb_opens_an_inspector_that_keeps_the_keyboard_and_esc_closes_it() {
    let fx = create_fixture();
    let mut rt = repo_source_rt(&fx);
    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("b".into()), plain());
    settle(&mut rt);
    let opened = rt
        .state
        .history
        .inspector
        .as_ref()
        .map(|inspector| inspector.detail.oid.clone())
        .expect("gb opens the inspector");

    press(&mut rt, Key::Text("j".into()), plain());
    press(&mut rt, Key::Enter, plain());
    assert_eq!(
        rt.state
            .history
            .inspector
            .as_ref()
            .map(|inspector| inspector.detail.oid.as_str()),
        Some(opened.as_str())
    );
    press(&mut rt, Key::Escape, plain());
    assert!(
        rt.state.history.inspector.is_none(),
        "Esc closes the inspector"
    );
}

#[test]
fn review_view_keeps_its_own_meaning_for_g_b_and_g_p() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    assert_eq!(rt.state.view(), WorkspaceView::Review);

    let before = rt.state.nav_open;
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("b".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.nav_open, !before, "g b toggles the navigator");

    // `g p` stays the previous-hunk key: nothing asks for a blame.
    let seq = rt.state.blame.seq;
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("p".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.blame.seq, seq);
    assert!(rt.state.source_rev.is_none());
}

#[test]
fn one_blame_thread_serves_every_file_and_wakes_the_window() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false).load_in_background();
    let mut rt = window_runtime(state);
    let fired = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&fired);
    rt.state.repository.set_waker(std::sync::Arc::new(move || {
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    }));
    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file(PRICING, true));
    while rt.state.is_loading() {
        assert!(rt.state.apply_next_answer());
    }

    press(&mut rt, Key::Text("B".into()), plain());
    let run = rt
        .state
        .blame
        .run
        .as_ref()
        .map(|run| run as *const _)
        .expect("a blame thread");
    let started = std::time::Instant::now();
    while !fired.load(std::sync::atomic::Ordering::SeqCst)
        && started.elapsed() < std::time::Duration::from_secs(10)
    {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert!(
        fired.load(std::sync::atomic::Ordering::SeqCst),
        "the blame thread wakes the window"
    );
    settle(&mut rt);

    // Another file is another request, but the same thread reads it.
    rt.update(|s, _| s.open_repo_file("tests/pricing_test.rs", true));
    while rt.state.is_loading() {
        assert!(rt.state.apply_next_answer());
    }
    assert_eq!(
        rt.state.blame.run.as_ref().map(|run| run as *const _),
        Some(run),
        "one blame thread for the window"
    );
}

#[test]
fn e_refuses_another_commits_version_with_a_sentence() {
    let fx = create_fixture();
    let mut rt = repo_source_rt(&fx);
    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("p".into()), plain());
    settle(&mut rt);
    assert!(rt.state.source_rev.is_some());

    rt.update(|s, _| s.open_in_editor(1));
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(said.contains("another commit's version"), "{said}");
}

#[test]
fn the_file_info_blame_row_never_hides_the_gutter() {
    let fx = create_fixture();
    let mut rt = repo_source_rt(&fx);
    press(&mut rt, Key::Text("2".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| s.request_dossier_if_wanted());
    settle(&mut rt);
    click_shown(&mut rt, "file-info-blame");
    settle(&mut rt);
    assert!(rt.state.blame.shown);
    click_shown(&mut rt, "file-info-blame");
    settle(&mut rt);
    assert!(rt.state.blame.shown, "the row only turns it on");
}

#[test]
fn the_blame_placeholder_matches_a_blamed_cell_in_both_layouts() {
    let rect = |rt: &Runtime<AppState>, key: &str| rt.presented(key).expect(key).0;
    for width in [1320.0f32, 520.0] {
        let fx = create_fixture();
        let state = AppState::from_config(fx.config.clone(), false);
        let mut rt = Runtime::new(state, view, (width, 800.0), Env::new(true, 2.0));
        rt.on_key = Some(handle_key);
        rt.frame(0.0);
        press(&mut rt, Key::Text("\\".into()), plain());
        settle(&mut rt);
        rt.update(|s, _| s.open_repo_file(PRICING, true));
        settle(&mut rt);
        rt.state.blame.now = Some(BLAME_NOW);
        press(&mut rt, Key::Text("B".into()), plain());
        settle(&mut rt);
        let blamed = rect(&rt, "blame-cell-1")[2];
        assert!(blamed > 0.0, "a blamed cell at {width}");
        // The lines of a file on their way are a blank cell of the same width.
        rt.state.blame.file = None;
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let placeholder = rect(&rt, "blame-cell-1")[2];
        assert_eq!(
            placeholder, blamed,
            "the placeholder and the blamed cell at {width} must be as wide"
        );
    }
}

/// A repository whose `a.rs` is renamed to `b.rs`, then to `c.rs`, with one line changed in
/// each rename.
fn rename_chain_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-b", "main"]);
    std::fs::write(repo.join("a.rs"), "one\ntwo\nthree\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "start"]);
    std::fs::rename(repo.join("a.rs"), repo.join("b.rs")).unwrap();
    std::fs::write(repo.join("b.rs"), "one\nTWO\nthree\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "rename a to b"]);
    std::fs::rename(repo.join("b.rs"), repo.join("c.rs")).unwrap();
    std::fs::write(repo.join("c.rs"), "one\nTWO\nTHREE\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "rename b to c"]);
    dir
}

/// A repository with one long source file, longer than the blame line cap.
fn long_source_repo(lines: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-b", "main"]);
    let text: String = (1..=lines).map(|line| format!("line {line}\n")).collect();
    std::fs::write(repo.join("long.rs"), text).unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "start"]);
    dir
}

/// A window on the repository at `repo`, as a test opens one.
fn window_on(repo: std::path::PathBuf) -> Runtime<AppState> {
    let config = GuiConfig {
        repo_path: repo,
        cli_base: None,
        target: DiffTarget::BranchAndWorkingTree,
        cli_theme: Some("auto".into()),
        open_pr: None,
        view: WorkspaceView::Review,
    };
    window_runtime(AppState::from_config(config, false))
}

#[test]
fn after_a_parent_blame_review_view_allows_the_editor() {
    let fx = create_fixture();
    let mut rt = repo_source_rt(&fx);
    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("p".into()), plain());
    settle(&mut rt);
    assert!(rt.state.source_rev.is_some());

    // The diff of the file is not an older version: `e` opens the file on disk again.
    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Review);
    assert_eq!(rt.state.source_rev, None);
    press(&mut rt, Key::Text("e".into()), plain());
    settle(&mut rt);
    let said = rt.state.status_message.clone().unwrap_or_default();
    assert!(
        !said.contains("another commit's version"),
        "the editor is allowed again: {said}"
    );
}

#[test]
fn ctrl_o_and_i_restore_the_version_a_parent_blame_peeled_back() {
    let dir = rename_chain_repo();
    let mut rt = window_on(dir.path().to_path_buf());
    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file("c.rs", true));
    settle(&mut rt);
    rt.state.blame.now = Some(BLAME_NOW);
    rt.state.active_diff_cursor = Some((DiffSide::New, 3, None));
    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    let target = rt
        .state
        .blame
        .file
        .as_ref()
        .and_then(|file| file.parent_target(3))
        .expect("a parent");
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("p".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.source_rev.as_deref(), Some(target.rev.as_str()));
    assert_eq!(rt.state.shown_path(), Some("b.rs"));

    window_key(&mut rt, Key::Text("o".into()), ctrl());
    settle(&mut rt);
    assert_eq!(rt.state.source_rev, None);
    assert_eq!(rt.state.shown_path(), Some("c.rs"));
    window_key(&mut rt, Key::Text("i".into()), ctrl());
    settle(&mut rt);
    assert_eq!(rt.state.source_rev.as_deref(), Some(target.rev.as_str()));
    assert_eq!(rt.state.shown_path(), Some("b.rs"));
}

#[test]
fn the_gutter_follows_the_view_when_the_cursor_is_far_away() {
    let dir = long_source_repo(25_000);
    let mut rt = window_on(dir.path().to_path_buf());
    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file("long.rs", true));
    settle(&mut rt);
    rt.state.blame.now = Some(BLAME_NOW);
    rt.state.focus = FocusPane::Diff;
    rt.poll = Some(crate::poll_state);
    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    assert!(rt.state.blame.shown);

    // `G` takes the cursor to the last line, which the first window does not cover.
    press(&mut rt, Key::Text("G".into()), plain());
    settle(&mut rt);
    let cursor = rt.state.cursor_line_in_pane();
    assert_eq!(cursor, 25_000);
    assert!(
        rt.state
            .blame
            .file
            .as_ref()
            .is_some_and(|file| file.covers(cursor)),
        "the last line is blamed"
    );

    // `gg` back to the first.
    press(&mut rt, Key::Text("g".into()), plain());
    press(&mut rt, Key::Text("g".into()), plain());
    settle(&mut rt);
    assert!(
        rt.state
            .blame
            .file
            .as_ref()
            .is_some_and(|file| file.covers(1)),
        "the first line is blamed"
    );

    // The wheel takes the view to the top while the cursor stays on the last line: the view
    // is what is blamed, not the cursor far below it.
    press(&mut rt, Key::Text("G".into()), plain());
    settle(&mut rt);
    assert!(
        rt.state
            .blame
            .file
            .as_ref()
            .is_some_and(|file| !file.covers(1)),
        "the last window is away from the top"
    );
    let (x, y) = rt
        .find(crate::preview::SOURCE_SCROLL_KEY)
        .expect("source pane");
    for _ in 0..500 {
        if rt.state.preview.text_scroll_offset() <= 0.0 {
            break;
        }
        rt.wheel(x, y, 10_000.0);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    assert!(
        rt.state
            .blame
            .file
            .as_ref()
            .is_some_and(|file| file.covers(1)),
        "the view at the top is blamed"
    );

    // Idle frames ask for nothing: the view is what is blamed and it is covered, so the
    // cursor far below it is not chased. An odd and an even number of frames both end here,
    // so the old alternation (ask around the view, then around the cursor, then around the
    // view again) cannot hide behind a frame count.
    let seq = rt.state.blame.seq;
    for frames in [5, 6] {
        for _ in 0..frames {
            rt.frame(1.0 / 60.0);
            assert!(
                !rt.state.poll_blame(),
                "an idle frame answers no blame and asks for no repaint"
            );
        }
        assert!(!rt.state.blame.loading, "no blame is on its way");
        assert_eq!(
            rt.state.blame.seq, seq,
            "{frames} idle frames ask for no blame while the cursor is outside the view"
        );
        assert!(
            rt.state
                .blame
                .file
                .as_ref()
                .is_some_and(|file| file.covers(1)),
            "the view at the top is still blamed"
        );
    }
}

#[test]
fn a_widening_blame_does_not_say_blame_read_again() {
    let fx = create_fixture();
    let mut rt = repo_source_rt(&fx);
    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.status_message.as_deref(), Some("Blame read."));
    rt.state.status_message = None;
    let file = rt.state.blame.file.clone().expect("the lines are read");
    let seq = rt.state.blame.seq;
    assert!(rt.state.apply_blame_answer(seq, Ok(file)));
    assert_eq!(rt.state.status_message, None, "a widening answer is quiet");
}

#[test]
fn a_dead_blame_thread_is_dropped_and_not_repainted() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false).load_in_background();
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file(PRICING, true));
    while rt.state.is_loading() {
        assert!(rt.state.apply_next_answer());
    }
    press(&mut rt, Key::Text("B".into()), plain());
    assert!(rt.state.blame.run.is_some());
    let seq = rt.state.blame.seq;
    assert!(
        rt.state
            .apply_blame_answer(seq, Err("The blame thread stopped.".into()))
    );
    assert!(
        rt.state.blame.run.is_none(),
        "the next request starts a new one"
    );
    assert!(
        !rt.state.poll_blame(),
        "a dead thread must not repaint every frame"
    );
    // Shown again, it starts a new thread.
    press(&mut rt, Key::Text("B".into()), plain());
    press(&mut rt, Key::Text("B".into()), plain());
    assert!(rt.state.blame.run.is_some());
}

#[test]
fn a_press_on_the_gutter_opens_the_inspector() {
    let fx = create_fixture();
    let mut rt = repo_source_rt(&fx);
    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    let commit = rt
        .state
        .blame
        .file
        .as_ref()
        .and_then(|file| file.at(2))
        .and_then(|line| line.commit.as_ref())
        .cloned()
        .expect("line 2's commit");
    click_shown(&mut rt, "blame-cell-2");
    settle(&mut rt);
    assert_eq!(
        rt.state
            .history
            .inspector
            .as_ref()
            .map(|inspector| inspector.detail.oid.as_str()),
        Some(commit.oid.as_str()),
        "a press on the gutter opens the blame commit"
    );
}

#[test]
fn enter_on_the_file_info_blame_row_turns_the_gutter_on() {
    let fx = create_fixture();
    let mut rt = repo_source_rt(&fx);
    press(&mut rt, Key::Text("2".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| s.request_dossier_if_wanted());
    settle(&mut rt);
    let row = rt
        .state
        .file_info
        .iter()
        .position(|row| row.blame)
        .expect("the dossier's blame row");
    rt.update(|s, _| s.file_info_cursor = row);
    rt.state.focus = FocusPane::Inspector;
    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(rt.state.blame.shown);
}

#[test]
fn a_working_tree_line_is_marked_not_committed_yet() {
    let fx = create_fixture();
    std::fs::write(
        fx.config.repo_path.join(PRICING),
        "// one more\n// and another\npub fn discount(price: i64, pct: i64) -> i64 {\n    let clamped = pct.clamp(0, 100);\n    price.saturating_sub(price.saturating_mul(clamped) / 100)\n}\n",
    )
    .unwrap();
    let mut rt = repo_source_rt(&fx);
    rt.state.active_diff_cursor = Some((DiffSide::New, 1, None));
    press(&mut rt, Key::Text("B".into()), plain());
    settle(&mut rt);
    let file = rt.state.blame.file.as_ref().expect("the lines are read");
    assert!(file.at(1).unwrap().uncommitted);
    assert!(file.at(2).unwrap().uncommitted);
    assert_eq!(file.at(3).unwrap().author(), "Reviewer");
    assert!(rt.find("blame-strip").is_some());
}

#[test]
fn an_overtaken_blame_answer_is_dropped() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false).load_in_background();
    let mut rt = window_runtime(state);
    press(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file(PRICING, true));
    while rt.state.is_loading() {
        assert!(rt.state.apply_next_answer());
    }
    assert_eq!(rt.state.main_view_mode, MainViewMode::Source);

    // `B` starts a run that is not awaited.
    press(&mut rt, Key::Text("B".into()), plain());
    assert!(rt.state.blame.run.is_some());
    let first = rt.state.blame.seq;
    // Hidden and shown again: a second request replaces the first.
    press(&mut rt, Key::Text("B".into()), plain());
    press(&mut rt, Key::Text("B".into()), plain());
    assert!(rt.state.blame.seq > first);

    let stale = {
        let workspace = rt.state.workspace.as_ref().expect("a workspace");
        glintdiff_core::blame::blame_file(
            &workspace.git,
            &workspace.context,
            &workspace.target,
            &glintdiff_core::blame::BlameRequest::around(PRICING, 1),
            BLAME_NOW,
        )
        .unwrap()
    };
    let before = rt.state.blame.file.clone();
    assert!(!rt.state.apply_blame_answer(first, Ok(stale)));
    assert_eq!(rt.state.blame.file, before, "the stale answer is dropped");
}

#[test]
fn the_file_info_blame_row_turns_the_gutter_on() {
    let fx = create_fixture();
    let mut rt = repo_source_rt(&fx);
    press(&mut rt, Key::Text("2".into()), plain());
    settle(&mut rt);
    rt.update(|s, _| s.request_dossier_if_wanted());
    settle(&mut rt);
    assert!(rt.state.file_info.iter().any(|row| row.blame));
    click_shown(&mut rt, "file-info-blame");
    settle(&mut rt);
    assert!(rt.state.blame.shown);
}

#[test]
fn the_view_switch_is_in_the_palette_and_opens_in_repo_view_from_the_config() {
    let fx = create_fixture();
    let mut config = fx.config.clone();
    config.view = WorkspaceView::Repo;
    let state = AppState::from_config_at(config, &crate::ConfigPaths::default(), false);
    assert_eq!(state.view(), WorkspaceView::Repo);
    assert_eq!(state.nav_scope, crate::NavScope::AllFiles);
    assert_eq!(state.inspector_tab, InspectorTab::AstSymbols);

    let entries = state.filtered_palette_entries();
    assert!(entries.iter().any(|entry| {
        entry.label == "Switch to Review View"
            && matches!(
                entry.action,
                crate::PaletteAction::SwitchWorkspaceView(WorkspaceView::Review)
            )
    }));
}

#[test]
fn repo_view_refuses_comments_and_gd_reads_an_unchanged_source() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-b", "main"]);
    std::fs::write(
        repo.join("a.rs"),
        "pub fn helper() -> i32 { 1 }\npub fn use_it() -> i32 { helper() }\n",
    )
    .unwrap();
    std::fs::write(repo.join("b.rs"), "pub fn call() -> i32 { helper() }\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);
    git(&["checkout", "-b", "feat/base"]);
    std::fs::write(repo.join("b.rs"), "pub fn call() -> i32 { helper() + 1 }\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "change"]);

    let config = GuiConfig {
        repo_path: repo.to_path_buf(),
        view: WorkspaceView::Repo,
        ..GuiConfig::default()
    };
    let mut rt = window_runtime(AppState::from_config(config, false));
    assert_eq!(rt.state.view(), WorkspaceView::Repo);
    assert!(rt.state.repo_files_loaded, "startup lists the repository");

    rt.update(|s, _| s.open_repo_file("a.rs", true));
    settle(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some("a.rs"));

    // `c` opens no composer in Repo View, changed or unchanged.
    window_key(&mut rt, Key::Text("c".into()), plain());
    assert!(!rt.state.composer_open);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(glintdiff_core::workspace_view::REPO_VIEW_COMMENT_REFUSAL)
    );

    // `gd` on the unchanged source goes to its definition there.
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, 2, Some(26))));
    window_key(&mut rt, Key::Text("g".into()), plain());
    window_key(&mut rt, Key::Text("d".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Repo);
    assert_eq!(
        rt.state.source_view.as_ref().map(|view| view.path.as_str()),
        Some("a.rs")
    );
    assert!(
        rt.state.jump_history.back_len() > 0,
        "status={:?} picker={} source={:?}",
        rt.state.status_message,
        rt.state.def_picker.is_some(),
        rt.state.source_view.as_ref().map(|v| v.path.as_str())
    );

    // Back in Review View, `Ctrl-o` returns into Repo View.
    window_key(&mut rt, Key::Text("\\".into()), plain());
    assert_eq!(rt.state.view(), WorkspaceView::Review);
    window_key(&mut rt, Key::Text("o".into()), ctrl());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Repo);
    assert_eq!(rt.state.selected_path.as_deref(), Some("a.rs"));
}

#[test]
fn repo_view_successor_lists_its_tree() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.switch_workspace_view(WorkspaceView::Repo, None);
    assert!(state.repo_files_loaded);

    let other = create_fixture();
    state.open_repository(other.config.repo_path.clone());
    state.wait_for_repository_open();
    assert_eq!(state.view(), WorkspaceView::Repo);
    assert_eq!(state.nav_scope, crate::NavScope::AllFiles);
    assert_eq!(state.main_view_mode, MainViewMode::Source);
    assert!(state.repo_files_loaded, "the new repository lists its tree");
    assert!(!state.repo_files.is_empty());
}

#[test]
fn repo_view_handoff_waits_for_the_file_listing() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false).load_in_background();
    let mut rt = window_runtime(state);
    settle(&mut rt);
    assert!(rt.state.focused.is_some(), "the first diff arrived");

    press(&mut rt, Key::Text("\\".into()), plain());
    rt.update(|s, _| s.settle());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Repo);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Source);
    assert!(
        rt.state.repo_files_loaded,
        "listing loaded={} pending={:?}",
        rt.state.repo_files_loaded, rt.state.pending_repo_handoff
    );
    assert_eq!(
        rt.state.source_view.as_ref().map(|view| view.path.as_str()),
        Some("src/pricing.rs"),
        "the handoff opened the file once the listing arrived"
    );
}

#[test]
fn repo_to_review_handoff_moves_to_the_nearest_line_without_full_context() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-b", "main"]);
    let mut base = String::new();
    for i in 1..=80 {
        base.push_str(&format!("let line_{i} = {i};\n"));
    }
    std::fs::write(repo.join("long.rs"), &base).unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);
    git(&["checkout", "-b", "feat/long"]);
    let changed = base.replacen("let line_2 = 2;", "let line_2 = 20;", 1);
    std::fs::write(repo.join("long.rs"), changed).unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "change"]);

    let config = GuiConfig {
        repo_path: repo.to_path_buf(),
        ..GuiConfig::default()
    };
    let mut rt = window_runtime(AppState::from_config(config, false));
    rt.update(|s, _| s.open_repo_file("long.rs", true));
    settle(&mut rt);
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, 60, None)));

    window_key(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Repo);
    window_key(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Review);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Diff);
    assert!(!rt.state.diff_opts.expand_all_context);
    assert!(
        rt.state
            .active_diff_cursor
            .is_some_and(|(_, line, _)| line <= 5),
        "nearest diff line: {:?}",
        rt.state.active_diff_cursor
    );
}

#[test]
fn all_files_asks_again_when_a_is_pressed_during_a_reload() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false).load_in_background();
    let mut rt = window_runtime(state);
    settle(&mut rt);

    window_key(&mut rt, Key::Text("r".into()), plain());
    window_key(&mut rt, Key::Text("a".into()), plain());
    rt.update(|s, _| s.settle());
    settle(&mut rt);
    assert_eq!(rt.state.nav_scope, crate::NavScope::AllFiles);
    assert!(rt.state.repo_files_loaded);
    assert!(!rt.state.repo_files.is_empty());
}

#[test]
fn sync_in_repo_view_does_not_move_the_side_panel_tab() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false).load_in_background();
    let mut rt = window_runtime(state);
    settle(&mut rt);
    window_key(&mut rt, Key::Text("\\".into()), plain());
    rt.update(|s, _| s.inspector_tab = InspectorTab::FileInfo);
    window_key(&mut rt, Key::Text("S".into()), plain());
    assert_eq!(rt.state.inspector_tab, InspectorTab::FileInfo);
}

/// Waits for the threaded search on its way and applies every event it sent, as the window's
/// poll does.
fn wait_for_search(rt: &mut Runtime<AppState>) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let events = rt.state.background.poll_search();
        let mut finished = false;
        for (seq, event) in events {
            let done = event.is_finished();
            rt.state.apply_search_event(seq, event);
            finished |= done;
        }
        if finished {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the search did not finish in time"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn alt() -> Mods {
    Mods {
        alt: true,
        ..Mods::default()
    }
}

#[test]
fn every_source_line_number_in_repo_view_starts_at_the_same_x() {
    let fx = create_fixture();
    let mut config = fx.config.clone();
    config.view = WorkspaceView::Repo;
    let state = AppState::from_config_at(config, &crate::ConfigPaths::default(), false);
    let mut rt = window_runtime(state);
    settle(&mut rt);

    rt.update(|s, _| s.open_repo_file("src/pricing.rs", true));
    settle(&mut rt);
    assert_eq!(
        rt.state.source_view.as_ref().map(|view| view.path.as_str()),
        Some("src/pricing.rs")
    );
    let gutter = rt.state.source_gutter.as_ref().expect("a gutter");
    assert!(
        gutter.lines.iter().any(|line| line.is_marked()),
        "the file has marked lines"
    );
    assert!(
        gutter.lines.iter().any(|line| !line.is_marked()),
        "and unmarked ones"
    );

    // Every line number is one cell right of the marker cell, marked or not.
    let xs: Vec<f32> = (1..=3)
        .map(|line| {
            rt.find(&crate::source_line_number_key(line))
                .unwrap_or_else(|| panic!("line number {line}"))
                .0
        })
        .collect();
    assert!(
        xs.windows(2).all(|pair| (pair[0] - pair[1]).abs() < 0.01),
        "line numbers at {xs:?}"
    );
}

#[test]
fn ctrl_o_returns_to_the_exact_line_after_full_context() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-b", "main"]);
    let mut base = String::new();
    for i in 1..=80 {
        base.push_str(&format!("let line_{i} = {i};\n"));
    }
    std::fs::write(repo.join("long.rs"), &base).unwrap();
    std::fs::write(repo.join("other.rs"), "let other = 0;\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);
    git(&["checkout", "-b", "feat/long"]);
    let changed = base.replacen("let line_2 = 2;", "let line_2 = 20;", 1);
    std::fs::write(repo.join("long.rs"), changed).unwrap();
    std::fs::write(repo.join("other.rs"), "let other = 1;\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "change"]);

    let config = GuiConfig {
        repo_path: repo.to_path_buf(),
        ..GuiConfig::default()
    };
    let mut rt = window_runtime(AppState::from_config(config, false));
    rt.update(|s, _| s.select_file("long.rs"));
    settle(&mut rt);
    assert_eq!(
        rt.state.focused.as_ref().map(|f| f.stat.path.as_str()),
        Some("long.rs")
    );

    // `F` shows the whole file, and the reader is on line 60.
    window_key(&mut rt, Key::Text("F".into()), plain());
    settle(&mut rt);
    assert!(rt.state.diff_opts.expand_all_context);
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, 60, None)));
    rt.frame(1.0 / 60.0);

    // A jump elsewhere remembers line 60; `Ctrl-o` goes back to it, not to the nearest change.
    rt.update(|s, tx| s.navigate_to_target("other.rs".into(), 1, DiffSide::New, true, Some(tx)));
    settle(&mut rt);
    assert_eq!(
        rt.state.focused.as_ref().map(|f| f.stat.path.as_str()),
        Some("other.rs")
    );
    window_key(&mut rt, Key::Text("o".into()), ctrl());
    settle(&mut rt);
    assert_eq!(
        rt.state.focused.as_ref().map(|f| f.stat.path.as_str()),
        Some("long.rs")
    );
    assert_eq!(
        rt.state
            .active_diff_cursor
            .map(|(side, line, _)| (side, line)),
        Some((DiffSide::New, 60))
    );
}

#[test]
fn whitespace_toggle_reads_the_repo_source_again_so_the_gutter_follows() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-b", "main"]);
    std::fs::write(repo.join("space.rs"), "let a = 1;\nlet b = 2;\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);
    git(&["checkout", "-b", "feat/space"]);
    std::fs::write(repo.join("space.rs"), "let  a = 1;\nlet b = 2;\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "space"]);

    let config = GuiConfig {
        repo_path: repo.to_path_buf(),
        view: WorkspaceView::Repo,
        ..GuiConfig::default()
    };
    let mut rt = window_runtime(AppState::from_config(config, false));
    settle(&mut rt);
    rt.update(|s, _| s.open_repo_file("space.rs", true));
    settle(&mut rt);
    assert!(
        rt.state
            .source_gutter
            .as_ref()
            .is_some_and(|gutter| !gutter.is_empty()),
        "a whitespace-only change marks the gutter"
    );

    window_key(&mut rt, Key::Text("w".into()), plain());
    settle(&mut rt);
    assert!(rt.state.diff_opts.ignore_whitespace);
    assert_eq!(
        rt.state.source_view.as_ref().map(|view| view.path.as_str()),
        Some("space.rs")
    );
    assert_eq!(rt.state.main_view_mode, MainViewMode::Source);
    assert!(
        rt.state
            .source_gutter
            .as_ref()
            .is_none_or(|gutter| gutter.is_empty()),
        "with whitespace ignored the gutter is empty: {:?}",
        rt.state.source_gutter
    );

    // Repo View has no context to expand and says so.
    window_key(&mut rt, Key::Text("F".into()), plain());
    settle(&mut rt);
    assert!(!rt.state.diff_opts.expand_all_context);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(glintdiff_core::workspace_view::CONTEXT_IN_REPO_VIEW_MESSAGE)
    );
}

#[test]
fn repo_view_always_draws_the_switcher_across_widths() {
    let fx = create_fixture();
    for width in [
        800.0, 900.0, 1000.0, 1100.0, 1200.0, 1320.0, 1400.0, 1600.0, 1700.0,
    ] {
        let mut config = fx.config.clone();
        config.view = WorkspaceView::Repo;
        let state = AppState::from_config_at(config, &crate::ConfigPaths::default(), false);
        let mut rt = Runtime::new(state, crate::view, (width, 820.0), Env::new(true, 2.0));
        for _ in 0..8 {
            rt.frame(1.0 / 60.0);
        }
        assert!(
            rt.find("view-switcher").is_some(),
            "{width}: Repo View always draws its switcher"
        );
        if width >= 1400.0 {
            assert!(
                rt.find("view-review").is_some(),
                "{width}: the switcher is the full [Review | Repo]"
            );
        }
    }
}

#[test]
fn review_view_keeps_mains_toolbar_without_the_switcher() {
    let fx = create_fixture();
    for width in [1320.0, 1400.0, 1600.0] {
        let state = background_state(&fx);
        let mut rt = Runtime::new(state, crate::view, (width, 820.0), Env::new(true, 2.0));
        for _ in 0..8 {
            rt.frame(1.0 / 60.0);
        }
        assert!(
            rt.find("view-switcher").is_none(),
            "{width}: Review View keeps main's toolbar"
        );
        let progress = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("toolbar-progress-text"))
            .expect("the progress text");
        assert!(
            !progress.text_cut,
            "{width}: the progress text is cut with an ellipsis, not hard-clipped"
        );
        let text = text_of_key(&rt, "toolbar-progress-text");
        assert!(
            text.contains("reviewed") && text.contains("notes"),
            "{width}: the progress text is whole: {text:?}"
        );
        // The text starts the area it is in and sits centered in it, as main has it: the
        // switcher may not move it left or by a pixel's worth of height.
        let area = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("toolbar-progress"))
            .expect("the progress area");
        assert!(
            (progress.rect[0] - area.rect[0]).abs() < 0.01,
            "{width}: the progress text starts its area: {:?} in {:?}",
            progress.rect,
            area.rect
        );
        let centered = area.rect[1] + (area.rect[3] - progress.rect[3]) / 2.0;
        assert!(
            (progress.rect[1] - centered).abs() < 0.75,
            "{width}: the progress text is centered in its area: {:?} in {:?}",
            progress.rect,
            area.rect
        );
    }
}

#[test]
fn cmd_click_works_after_a_jump_while_the_modifier_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let mut rt = window_runtime_with_modifiers(
        AppState::from_config(code_nav_repo(dir.path()), false).load_in_background(),
    );
    settle(&mut rt);
    window_key(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Repo);
    rt.update(|s, _| s.open_repo_file("src/app.rs", true));
    settle(&mut rt);

    let primary = Mods {
        cmd: true,
        ..Mods::default()
    };
    hold_modifiers(&mut rt, primary);
    assert!(rt.state.nav_modifier_held);
    // `add_tax` is defined in `src/calc.rs`, which the jump opens while the modifier is held.
    let id = rt
        .state
        .source_identifiers
        .get(4)
        .and_then(|ids| ids.iter().find(|i| i.name == "add_tax"))
        .expect("`add_tax` on line 5")
        .clone();
    let (x, y) = rt
        .find(&format!("n:5:{}", id.start_byte))
        .expect("a link on `add_tax`");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert_eq!(
        rt.state.source_view.as_ref().map(|view| view.path.as_str()),
        Some("src/calc.rs")
    );
    // The file that arrived is parsed again while the modifier is still held.
    assert!(
        !rt.state.source_identifiers.is_empty(),
        "the new source is parsed again"
    );
    let add_tax = rt
        .state
        .source_identifiers
        .get(1)
        .and_then(|ids| ids.iter().find(|i| i.name == "add_tax"))
        .expect("`add_tax` in src/calc.rs");
    assert!(
        rt.find(&format!("n:2:{}", add_tax.start_byte)).is_some(),
        "its identifiers are links"
    );
}

#[test]
fn handing_an_unchanged_file_back_to_review_opens_the_last_changed_file_at_its_line() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Reviewer")
            .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
            .env("GIT_COMMITTER_NAME", "Reviewer")
            .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-b", "main"]);
    std::fs::write(repo.join("a.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
    std::fs::write(repo.join("new.rs"), "pub fn n() -> i32 { 2 }\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "initial"]);
    git(&["checkout", "-b", "feat/hand"]);
    std::fs::write(repo.join("new.rs"), "pub fn n() -> i32 { 20 }\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "change"]);

    let config = GuiConfig {
        repo_path: repo.to_path_buf(),
        ..GuiConfig::default()
    };
    let mut rt = window_runtime(AppState::from_config(config, false));
    settle(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some("new.rs"));

    window_key(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Repo);
    rt.update(|s, _| s.open_repo_file("a.rs", true));
    settle(&mut rt);
    assert_eq!(rt.state.selected_path.as_deref(), Some("a.rs"));

    window_key(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Review);
    assert_eq!(rt.state.selected_path.as_deref(), Some("new.rs"));
    assert_eq!(rt.state.main_view_mode, MainViewMode::Diff);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some("Jumped to new.rs:1")
    );
}

#[test]
fn handing_back_to_the_review_says_when_there_is_no_changed_file() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    let out = Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success());
    std::fs::write(repo.join("a.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
    let out = Command::new("git")
        .args(["add", "."])
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Reviewer")
        .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
        .env("GIT_COMMITTER_NAME", "Reviewer")
        .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
        .output()
        .unwrap();
    assert!(out.status.success());
    let out = Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Reviewer")
        .env("GIT_AUTHOR_EMAIL", "reviewer@example.com")
        .env("GIT_COMMITTER_NAME", "Reviewer")
        .env("GIT_COMMITTER_EMAIL", "reviewer@example.com")
        .output()
        .unwrap();
    assert!(out.status.success());

    let config = GuiConfig {
        repo_path: repo.to_path_buf(),
        ..GuiConfig::default()
    };
    let mut rt = window_runtime(AppState::from_config(config, false));
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Review);
    window_key(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Repo);
    window_key(&mut rt, Key::Text("\\".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Review);
    assert_eq!(
        rt.state.status_message.as_deref(),
        Some(glintdiff_core::workspace_view::NO_CHANGED_FILE_MESSAGE)
    );
}

/// `⇧⌘F` on macOS, `Ctrl+Shift+F` elsewhere: the same chord `handle_key` reads.
fn command_shift() -> Mods {
    Mods {
        ctrl: true,
        shift: true,
        ..Mods::default()
    }
}

#[test]
fn find_in_file_finds_matches_and_enter_walks_them_from_the_field() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file("src/pricing.rs");
    state.toggle_diff_source_mode();
    assert_eq!(state.main_view_mode, MainViewMode::Source);
    let mut rt = window_runtime(state);
    settle(&mut rt);

    window_key(&mut rt, Key::Text("f".into()), command());
    settle(&mut rt);
    assert!(rt.state.find.is_some(), "⌘F opens the bar");

    assert!(
        rt.find(crate::FIND_INPUT_KEY).is_some(),
        "the find bar is drawn"
    );
    assert_eq!(rt.state.focus, FocusPane::Diff);
    assert!(
        field_has_focus(&rt, crate::FIND_INPUT_KEY),
        "the find field has the keyboard"
    );

    window_key(&mut rt, Key::Text("price".into()), plain());
    settle(&mut rt);
    let find = rt.state.find.as_ref().unwrap();
    assert!(find.matches.len() >= 2, "{:?}", find.matches);
    assert!(find.count_label().contains("of"), "{}", find.count_label());
    let first = find.current_match().unwrap();

    // `Alt-r` switches the regular expression on, from the field.
    window_key(&mut rt, Key::Text("r".into()), alt());
    settle(&mut rt);
    assert!(rt.state.find.as_ref().unwrap().query.options.regex);
    window_key(&mut rt, Key::Text("r".into()), alt());
    settle(&mut rt);

    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    let second = rt.state.find.as_ref().unwrap().current_match().unwrap();
    assert_ne!((first.line, first.column), (second.line, second.column));

    // The bar takes its place in the layout above the panes: it covers no line.
    let bar = rect_of_key(&rt, crate::FIND_INPUT_KEY);
    let header = rect_of_key(&rt, "source-file-header");
    assert!(
        bar[1] + bar[3] <= header[1] + 0.5,
        "the bar is laid out above the file, not over it: {bar:?} {header:?}"
    );

    // With the focus elsewhere the keys are the window's again: `j` moves the cursor and
    // `⌘K` opens the palette, as they do without a find bar.
    rt.update(|_, tx| tx.blur());
    settle(&mut rt);
    let typed = rt.state.find_input.text.clone();
    window_key(&mut rt, Key::Text("j".into()), plain());
    settle(&mut rt);
    assert_eq!(rt.state.find_input.text, typed, "j is not a find key here");
    window_key(&mut rt, Key::Command('k'), command());
    settle(&mut rt);
    assert!(rt.state.palette_open, "⌘K opens the palette");
    rt.state.palette_open = false;

    // With the field blurred, `⌘F` gives it the keyboard back.
    rt.update(|_, tx| tx.blur());
    settle(&mut rt);
    window_key(&mut rt, Key::Text("f".into()), command());
    settle(&mut rt);
    assert!(
        field_has_focus(&rt, crate::FIND_INPUT_KEY),
        "⌘F refocuses an open find bar"
    );

    rt.state.close_find();
    assert!(rt.state.find.is_none(), "the bar closes");
}

#[test]
fn command_shift_f_searches_the_repository_and_a_result_opens_in_repo_view() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    settle(&mut rt);

    window_key(&mut rt, Key::Text("f".into()), command_shift());
    settle(&mut rt);
    assert!(rt.state.search_open);
    window_key(&mut rt, Key::Text("p".into()), plain());
    settle(&mut rt);
    window_key(&mut rt, Key::Enter, plain());
    wait_for_search(&mut rt);
    settle(&mut rt);
    let search = rt.state.search.as_ref().unwrap();
    assert!(!search.running);
    assert!(search.results.len() >= 3, "{:?}", search.results);
    assert!(
        search
            .results
            .iter()
            .any(|found| found.path == "src/pricing.rs"),
        "{:?}",
        search.results
    );

    // The list keys move the selection while the query field keeps the keyboard.
    assert!(
        field_has_focus(&rt, crate::SEARCH_INPUT_KEY),
        "the query field has the keyboard: {:?}",
        rt.elements()
            .into_iter()
            .filter(|e| e.focused && !e.exiting)
            .map(|e| e.path)
            .collect::<Vec<_>>()
    );
    window_key(&mut rt, Key::Down, plain());
    settle(&mut rt);
    assert_eq!(rt.state.search.as_ref().unwrap().selected, 1);
    window_key(&mut rt, Key::Tab, plain());
    settle(&mut rt);
    assert_eq!(rt.state.search.as_ref().unwrap().selected, 2);

    window_key(&mut rt, Key::Enter, plain());
    settle(&mut rt);
    assert!(!rt.state.search_open);
    assert_eq!(rt.state.view(), WorkspaceView::Repo);
    assert_eq!(rt.state.main_view_mode, MainViewMode::Source);
    assert_eq!(rt.state.shown_path(), Some("src/pricing.rs"));

    // `Ctrl-o` goes back to the review the search started in.
    window_key(&mut rt, Key::Text("o".into()), ctrl());
    settle(&mut rt);
    assert_eq!(rt.state.view(), WorkspaceView::Review);
}

#[test]
fn g_r_lists_the_textual_references_of_the_symbol_under_the_cursor() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.select_file("src/pricing.rs");
    state.toggle_diff_source_mode();
    state.active_diff_cursor = Some((DiffSide::New, 1, None));
    let mut rt = window_runtime(state);
    settle(&mut rt);

    window_key(&mut rt, Key::Text("g".into()), plain());
    window_key(&mut rt, Key::Text("r".into()), plain());
    settle(&mut rt);
    wait_for_search(&mut rt);
    settle(&mut rt);
    assert!(rt.state.search_open);
    let search = rt.state.search.as_ref().unwrap();
    assert!(search.heading().contains("Textual references"));
    assert!(search.heading().contains("same language family"));
    assert!(
        search.heading().contains("discount"),
        "the list names the symbol: {}",
        search.heading()
    );
    assert!(
        search
            .results
            .iter()
            .any(|found| found.path == "src/pricing.rs"),
        "{:?}",
        search.results
    );
}

#[test]
fn the_sidebar_filters_the_repository_tree_and_the_palette_does_the_rest() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.switch_workspace_view(WorkspaceView::Repo, None);
    state.ensure_repo_files_loaded();
    let mut rt = window_runtime(state);
    settle(&mut rt);
    assert!(rt.state.repo_files_loaded);

    // Typing into the field filters the tree.
    rt.state.tree_filter_path = rune::TextEdit::new("tests/");
    rt.update(|s, _| s.sync_tree_filter_path());
    settle(&mut rt);
    assert_eq!(
        rt.state.repo_files_shown(),
        ["tests/pricing_test.rs"].map(str::to_string)
    );
    assert_eq!(rt.state.tree_filter_summary(), Some("1 of 2 files"));

    // The chips' commands are in the palette too, so the filters work without the mouse.
    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::ClearFileFilters));
    settle(&mut rt);
    assert!(!rt.state.tree_filters.is_active());
    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::CycleFileLanguage));
    settle(&mut rt);
    assert_eq!(rt.state.tree_filters.language.as_deref(), Some("Rust"));
    rt.update(|s, _| s.execute_palette_action(crate::PaletteAction::ToggleGeneratedFiles));
    settle(&mut rt);
    assert!(rt.state.tree_filters.hide_generated);

    // `gF` puts the keyboard in the filter field.
    window_key(&mut rt, Key::Text("g".into()), plain());
    window_key(&mut rt, Key::Text("F".into()), plain());
    settle(&mut rt);
    assert!(
        field_has_focus(&rt, crate::TREE_FILTER_INPUT_KEY)
            || rt.state.pending_focus == Some(crate::TREE_FILTER_INPUT_KEY),
        "pending {:?} focused {}",
        rt.state.pending_focus,
        field_has_focus(&rt, crate::TREE_FILTER_INPUT_KEY)
    );
    assert_eq!(rt.state.view(), WorkspaceView::Repo);
}

#[test]
fn an_overtaken_search_and_a_cancelled_one_do_not_answer_the_next() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false);
    let mut rt = window_runtime(state);
    settle(&mut rt);

    // A run starts and is not awaited: the query is changed underneath it.
    window_key(&mut rt, Key::Text("f".into()), command_shift());
    settle(&mut rt);
    window_key(&mut rt, Key::Text("price".into()), plain());
    settle(&mut rt);
    window_key(&mut rt, Key::Enter, plain());
    let first = rt.state.search.as_ref().unwrap().seq;
    // The new query replaces the run through the worker, before any answer was taken.
    rt.state.search_input = rune::TextEdit::new("clamp");
    rt.update(|s, _| s.sync_search_input());
    window_key(&mut rt, Key::Enter, plain());
    let second = rt.state.search.as_ref().unwrap().seq;
    assert!(second > first, "a new run takes a new number");
    wait_for_search(&mut rt);
    settle(&mut rt);
    let search = rt.state.search.as_ref().unwrap();
    assert!(!search.running);
    assert!(!search.results.is_empty(), "{:?}", search.results);
    assert!(
        search
            .results
            .iter()
            .all(|found| found.line_text.to_lowercase().contains("clamp")),
        "the answers are the second query's: {:?}",
        search.results
    );

    // A late answer of the first run is dropped by its number.
    rt.state.apply_search_event(
        first,
        glintdiff_core::search::SearchEvent::Batch {
            matches: vec![glintdiff_core::search::SearchMatch {
                path: "stale.txt".into(),
                line: 1,
                column: 0,
                length: 5,
                line_text: "stale".into(),
                is_definition: false,
            }],
            scanned: 2,
            total: 10,
        },
    );
    assert!(
        rt.state
            .search
            .as_ref()
            .unwrap()
            .results
            .iter()
            .all(|found| found.path != "stale.txt")
    );

    // Closing the dialog stops the run on its way: nothing of it is left to poll.
    rt.state.close_search();
    assert!(rt.state.background.poll_search().is_empty());

    // A new search after that still answers.
    window_key(&mut rt, Key::Text("f".into()), command_shift());
    settle(&mut rt);
    window_key(&mut rt, Key::Text("discount".into()), plain());
    window_key(&mut rt, Key::Enter, plain());
    wait_for_search(&mut rt);
    settle(&mut rt);
    assert!(
        rt.state
            .search
            .as_ref()
            .unwrap()
            .results
            .iter()
            .any(|found| found.path == "src/pricing.rs")
    );
    rt.state.close_search();
}

#[test]
fn the_palette_puts_repository_files_and_repo_view_commands_first_in_repo_view() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false);
    state.switch_workspace_view(WorkspaceView::Repo, None);
    state.ensure_repo_files_loaded();
    let mut rt = window_runtime(state);
    settle(&mut rt);

    rt.state.palette_query = rune::TextEdit::new("pricing");
    let entries = rt.state.filtered_palette_entries();
    assert_eq!(
        entries.first().map(|entry| entry.group),
        Some(crate::PaletteGroup::Files)
    );
    assert_eq!(
        entries.first().map(|entry| entry.label.as_str()),
        Some("src/pricing.rs"),
        "a repository file comes first"
    );

    rt.state.palette_query = rune::TextEdit::new("search repository");
    let entries = rt.state.filtered_palette_entries();
    assert_eq!(
        entries.first().map(|entry| entry.group),
        Some(crate::PaletteGroup::RepoView)
    );
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.label == "Search Repository…")
            .count(),
        1,
        "the command is not listed twice"
    );
}

/// Frames until the background worker has answered every load the jump asked for.
fn wait_until_settled(rt: &mut Runtime<AppState>) {
    rt.update(|s, _| s.settle());
    settle(rt);
}

#[test]
fn a_search_jump_to_a_file_that_is_not_loaded_lands_on_its_line() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false).load_in_background();
    let mut rt = window_runtime(state);
    settle(&mut rt);

    // The source shows `src/pricing.rs`; the match is in `tests/pricing_test.rs`.
    window_key(&mut rt, Key::Text("f".into()), command_shift());
    settle(&mut rt);
    window_key(&mut rt, Key::Text("clamps_pct".into()), plain());
    window_key(&mut rt, Key::Enter, plain());
    wait_for_search(&mut rt);
    settle(&mut rt);
    let search = rt.state.search.as_ref().unwrap();
    let found = search.results.first().cloned().expect("a match");
    assert_eq!(found.path, "tests/pricing_test.rs", "{:?}", search.results);
    assert!(found.column > 0, "the fixture's match is past the indent");

    window_key(&mut rt, Key::Enter, plain());
    wait_until_settled(&mut rt);
    assert_eq!(rt.state.shown_path(), Some("tests/pricing_test.rs"));
    assert_eq!(
        rt.state.active_diff_cursor,
        Some((DiffSide::New, found.line, Some(found.column))),
        "the jump's line and column, not the first line of the file"
    );
    let line = rt.state.source_line_key(2);
    assert!(
        row_is_visible(&rt, rt.state.main_scroll_key(), &line),
        "the jumped-to row is in view"
    );
}

#[test]
fn a_search_jump_to_the_file_in_the_pane_keeps_the_match_column() {
    let fx = create_fixture();
    let state = AppState::from_config(fx.config.clone(), false).load_in_background();
    let mut rt = window_runtime(state);
    settle(&mut rt);

    // The pane shows `src/pricing.rs`; "clamp" is on its line 2, past the indent.
    window_key(&mut rt, Key::Text("f".into()), command_shift());
    settle(&mut rt);
    window_key(&mut rt, Key::Text("clamp".into()), plain());
    window_key(&mut rt, Key::Enter, plain());
    wait_for_search(&mut rt);
    settle(&mut rt);
    let found = rt
        .state
        .search
        .as_ref()
        .unwrap()
        .results
        .first()
        .cloned()
        .expect("a match");
    assert_eq!(found.path, "src/pricing.rs");
    assert!(found.column > 0, "the match is past the indent");

    window_key(&mut rt, Key::Enter, plain());
    wait_until_settled(&mut rt);
    assert_eq!(rt.state.shown_path(), Some("src/pricing.rs"));
    assert_eq!(
        rt.state.active_diff_cursor,
        Some((DiffSide::New, found.line, Some(found.column))),
        "a jump to the file already in the pane keeps the match column"
    );
}

#[test]
fn a_search_jump_inside_repo_view_comes_back_with_ctrl_o_and_goes_on_with_ctrl_i() {
    let fx = create_fixture();
    let mut state = AppState::from_config(fx.config.clone(), false).load_in_background();
    state.switch_workspace_view(WorkspaceView::Repo, None);
    state.ensure_repo_files_loaded();
    let mut rt = window_runtime(state);
    // The startup listing and the handoff's file are answered before the test's own file is
    // asked for, or the handoff would open over it.
    wait_until_settled(&mut rt);
    rt.update(|s, _| s.open_repo_file("tests/pricing_test.rs", true));
    wait_until_settled(&mut rt);
    rt.update(|s, _| s.active_diff_cursor = Some((DiffSide::New, 2, None)));
    settle(&mut rt);

    // The match is in another file, `src/pricing.rs`.
    window_key(&mut rt, Key::Text("f".into()), command_shift());
    settle(&mut rt);
    window_key(&mut rt, Key::Text("clamp".into()), plain());
    window_key(&mut rt, Key::Enter, plain());
    wait_for_search(&mut rt);
    settle(&mut rt);
    assert_eq!(
        rt.state
            .search
            .as_ref()
            .unwrap()
            .results
            .first()
            .map(|found| found.path.as_str()),
        Some("src/pricing.rs")
    );
    window_key(&mut rt, Key::Enter, plain());
    wait_until_settled(&mut rt);
    assert_eq!(rt.state.shown_path(), Some("src/pricing.rs"));
    assert_eq!(
        rt.state.active_diff_cursor.map(|(_, line, _)| line),
        Some(2)
    );

    // The jump is in the history: back to the file and line the reviewer was on.
    window_key(&mut rt, Key::Text("o".into()), ctrl());
    wait_until_settled(&mut rt);
    assert_eq!(rt.state.shown_path(), Some("tests/pricing_test.rs"));
    assert_eq!(
        rt.state.active_diff_cursor.map(|(_, line, _)| line),
        Some(2),
        "the line the reviewer came from"
    );

    // And forward again to the match.
    window_key(&mut rt, Key::Text("i".into()), ctrl());
    wait_until_settled(&mut rt);
    assert_eq!(rt.state.shown_path(), Some("src/pricing.rs"));
    assert_eq!(
        rt.state.active_diff_cursor.map(|(_, line, _)| line),
        Some(2)
    );
}
