//! Rune UI views for `glintdiff-gui`:
//! - Top toolbar + optional `"Changes detected — press r to reload"` banner
//! - Left file navigator (Triage Groups / Churn / Path / Unreviewed + filters)
//! - Main diff viewer (Side-by-Side / Unified, `rune_kit::syntax`, intra-line word diff, inline comments)
//! - Toggleable right side panel (`Comments`, `AST Symbols`, `PR & Jira`, `AI`)
//! - Command palette (`⌘K` / `Ctrl+K`) & Inline Comment Composer modals

use std::borrow::Cow;
use std::rc::Rc;

use glintdiff_core::classify::TriageBucket;
use glintdiff_core::comment_fold;
use glintdiff_core::comment_labels::{LabelIcon, LabelPick, LabelSet, display_name};
use glintdiff_core::diff::{DiffLine, DiffLineKind};
use glintdiff_core::focus::FocusPane;
use glintdiff_core::font_settings::ResolvedFonts;
use glintdiff_core::git::{DiffTarget, FlatTreeRow};
use glintdiff_core::history::HistorySubView;
use glintdiff_core::providers::{ReviewVerdict, build_publish_request_from_comments};
use glintdiff_core::pull_request::{review_phrase, review_title};
use glintdiff_core::references::IssuePin;
use glintdiff_core::store::{CommentState, DerivedStatus, DiffSide, ReviewComment};
use rune::{
    ChromeInsets, Color, Cursor, Drag, El, GrowthSpec, Icon, KeyEvent, Phase, PointerEvent,
    ScrollSpec, Spring, Tx, col, el, icon, row, text,
};
use rune_kit::syntax::SyntaxTheme;
use rune_kit::{Kit, TextInput};

use crate::assistant_ui::render_assistant_body;
use crate::description_ui::render_comment_body;
use crate::focus_ui::{
    MAIN_PANE_EMPTY_KEY, MAIN_PANE_KEY, NAV_PANE_KEY, NAV_SCROLL_KEY, NavHeading, SIDE_PANEL_KEY,
    SIDE_PANEL_SCROLL_KEY, pane_region, track_side_panel_scroll,
};
use crate::links_ui::{link_label, linked_text};
use crate::panel_toggle::{SidePanel, toggle_button};
use crate::pull_request_ui::mount_open_pull_request;
use crate::repository_ui::mount_switch_confirm;
use crate::rows::{
    DiffRow, DiffRows, NavRow, NavRows, PaletteRow, PaletteRows, SourceLines, comment_of_row,
    unified_line_anchor,
};
use crate::settings::mount_settings_modal;
use crate::start_ui::render_start_page;
use crate::submodule_ui::{change_labels, pointer_card};
use crate::symbols_ui::render_symbols_tab;
use crate::syntax::{diff_code_el, diff_code_el_interactive, syntax_theme};
use crate::theme::{GuiTheme, from_rgb};
use crate::{
    AppState, COMPOSER_INPUT_KEY, DEFAULT_INSPECTOR_WIDTH, DEFAULT_NAV_WIDTH, DiffLayoutMode,
    InspectorTab, MAX_INSPECTOR_WIDTH, MAX_NAV_WIDTH, MIN_INSPECTOR_WIDTH, MIN_NAV_WIDTH,
    MainViewMode, NavFilter, NavScope, NavViewMode, PALETTE_INPUT_KEY, PALETTE_SCROLL_KEY,
    PUBLISH_INPUT_KEY, ThemePickerGroup, WorkspaceView, diff_line_element_key,
    source_line_element_key, source_line_number_key,
};
use glintdiff_core::workspace_view::{SourceGutterChange, TreeBadge};

/// Renders the full GlintDiff desktop workspace shell + overlays.
pub fn render_app(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    chrome_insets: ChromeInsets,
    system_dark: bool,
    system_reduced_motion: bool,
) -> El {
    let syn = syntax_theme(theme, kit);
    // The keys that act on the cursor row ask which version of the rows is on screen.
    s.main_view_begins();
    // What is built from here on is of the repository that is open now.
    s.repository_drawn();
    // The permission card of Code Mode counts from the first frame that shows it.
    s.permission_card_built.set(None);

    let mut root = col()
        .key("glintdiff-root")
        .w_full()
        .h_full()
        .fill(theme.bg)
        .child(render_toolbar(s, theme, kit, chrome_insets, system_dark));

    if let Some(notice) = crate::crash_ui::render_crash_notice(s, theme, kit) {
        root = root.child(notice);
    }
    if s.view() == WorkspaceView::Repo
        && s.is_read_only_browse()
        && !s.covers_review()
        && let Some(banner) = render_browse_banner(s, theme, kit)
    {
        root = root.child(banner);
    }
    if s.dirty_banner && !s.covers_review() {
        root = root.child(render_dirty_banner(theme, kit));
    }
    // Find takes its place in the layout, under the toolbar: it never covers a line.
    if s.find.is_some() && s.main_view_mode == MainViewMode::Source && s.workspace.is_some() {
        root = root.child(render_find_bar(s, theme, kit));
    }

    if s.workspace.is_some() {
        // The workspace stays mounted under the start page: unmounting it would drop the
        // scroll position of every pane, and the page is only a look away from the review.
        let mut body = row().key("workspace-body").w_full().grow(1.0).min_h(0.0);
        if s.nav_open {
            body = body
                .child(render_navigator(s, theme, kit))
                .child(render_nav_splitter(theme));
        }
        body = body.child(render_diff_pane(s, theme, kit, &syn));
        if s.inspector_open {
            body = body
                .child(render_inspector_splitter(theme))
                .child(render_inspector(s, theme, kit));
        }
        let mut slot = col()
            .key("workspace-content")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(body);
        if s.queue.page.open {
            // The Review Queue page covers the review, and Home when it shows: one page at a
            // time, so no element of Home is built under it.
            slot = slot.child(
                col()
                    .key("queue-page-layer")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .fill(theme.bg)
                    .on_press(|_: &mut AppState| {})
                    .child(crate::queue_page_ui::render_queue_page(s, theme, kit, &syn)),
            );
        } else if s.start_page_open {
            // An opaque layer over the whole body: the review cannot be clicked, scrolled or
            // focused while the page covers it.
            slot = slot.child(
                col()
                    .key("start-page-layer")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .fill(theme.bg)
                    .on_press(|_: &mut AppState| {})
                    .child(render_start_page(s, theme, kit)),
            );
        }
        root = root.child(slot);
    } else {
        // No repository is open: the start page, which also says why one that was named
        // could not be opened, or the Review Queue page over it.
        root = if s.queue.page.open {
            root.child(
                col()
                    .key("queue-page-layer")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .child(crate::queue_page_ui::render_queue_page(s, theme, kit, &syn)),
            )
        } else {
            root.child(render_start_page(s, theme, kit))
        };
    }

    s.main_view_ends();
    root = root.child(render_status_bar(s, theme, kit));

    let mut overlays = Vec::new();
    mount_palette(s, theme, kit, &mut overlays);
    mount_search(s, theme, kit, &mut overlays);
    mount_composer(s, theme, kit, &mut overlays);
    mount_publish_modal(s, theme, kit, &mut overlays);
    crate::thread_actions_ui::mount_thread_dialog(s, theme, kit, &mut overlays);
    mount_open_pull_request(s, theme, kit, &mut overlays);
    crate::review_queue_ui::mount_snooze_question(s, theme, kit, &mut overlays);
    crate::code_mode_ui::mount_trust_dialog(s, theme, kit, &mut overlays);
    mount_def_picker(s, theme, kit, &mut overlays);
    mount_peek_modal(s, theme, kit, &mut overlays);
    mount_theme_picker(s, theme, kit, system_dark, &mut overlays);
    mount_settings_modal(
        s,
        theme,
        kit,
        system_dark,
        system_reduced_motion,
        &mut overlays,
    );
    mount_about_modal(s, theme, kit, &mut overlays);
    crate::crash_ui::mount_crash_report(s, theme, kit, &mut overlays);
    crate::worktree_ui::mount(s, theme, kit, &mut overlays);
    // Above everything else: it is asked while another dialog holds the text in question.
    mount_switch_confirm(s, theme, kit, &mut overlays);
    // A dialog over the permission card hides it; the start page and the Review Queue page do
    // too, and so does a window that is off screen or does not have the keyboard.
    crate::code_mode_ui::card_built(
        s,
        overlays.is_empty()
            && !s.start_page_open
            && !s.queue.page.open
            && s.window_visible
            && s.window_focused,
        std::time::Instant::now(),
    );
    // A link's preview card floats over whatever the link is in.
    crate::link_card_ui::mount_link_card(s, theme, kit, &mut overlays);

    let mut layered = el()
        .key("glintdiff-window")
        .w_full()
        .h_full()
        // A folder dropped anywhere on the window is opened as a repository.
        .on_drop_files(
            |st: &mut AppState, paths: &[std::path::PathBuf], _: &mut Tx| {
                st.open_dropped(paths);
            },
        )
        .child(root);
    for ov in overlays {
        layered = layered.child(ov);
    }
    layered
}

/// Whether text is larger than the default the chrome rows were laid out for.
fn chrome_wraps(theme: &GuiTheme) -> bool {
    theme.fonts.interface_scale > 1.0 || theme.fonts.code_scale() > 1.0
}

/// Lets a row of chrome controls wrap onto further lines once text is larger than the default
/// the chrome was laid out for, instead of clipping at the pane edge. At the default size the
/// row is returned untouched.
fn wrap_when_enlarged(controls: El, theme: &GuiTheme) -> El {
    if chrome_wraps(theme) {
        controls.flex_wrap()
    } else {
        controls
    }
}

/// A row mixing code-font and interface-font text. The two fonts are sized independently, so
/// once they differ from the defaults the row centres them instead of top-aligning.
pub(crate) fn symbol_row(theme: &GuiTheme) -> El {
    if theme.fonts == ResolvedFonts::default() {
        row()
    } else {
        row().center_y()
    }
}

fn render_nav_splitter(theme: &GuiTheme) -> El {
    el().key("nav-splitter")
        .w(5.0)
        .h_full()
        .fill(theme.border_subtle.alpha(0.5))
        .cursor(Cursor::ResizeColumn)
        .on_drag(
            |st: &mut AppState, d: &mut Drag, _tx: &mut Tx| match d.phase {
                Phase::Down => d.data = st.nav_width,
                Phase::Move | Phase::Up => {
                    st.nav_width = (d.data + d.dx).clamp(MIN_NAV_WIDTH, MAX_NAV_WIDTH);
                }
            },
        )
        .on_double_press(|st: &mut AppState| {
            st.nav_width = DEFAULT_NAV_WIDTH;
        })
}

fn render_inspector_splitter(theme: &GuiTheme) -> El {
    el().key("inspector-splitter")
        .w(5.0)
        .h_full()
        .fill(theme.border_subtle.alpha(0.5))
        .cursor(Cursor::ResizeColumn)
        .on_drag(
            |st: &mut AppState, d: &mut Drag, _tx: &mut Tx| match d.phase {
                Phase::Down => d.data = st.inspector_width,
                Phase::Move | Phase::Up => {
                    st.inspector_width =
                        (d.data - d.dx).clamp(MIN_INSPECTOR_WIDTH, MAX_INSPECTOR_WIDTH);
                }
            },
        )
        .on_double_press(|st: &mut AppState| {
            st.inspector_width = DEFAULT_INSPECTOR_WIDTH;
        })
}

/// A house: the title bar's way back to the start page.
static HOME_ICON: Icon = Icon {
    name: "glintdiff-home",
    view: 15.0,
    body: concat!(
        r#"<path d="M1.5 7 7.5 2l6 5" stroke="currentColor" stroke-width="1" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#,
        r#"<path d="M3.5 6.5V12.5H11.5V6.5" stroke="currentColor" stroke-width="1" fill="none" stroke-linejoin="round"/>"#
    ),
};

/// The Home button beside the file navigator toggle: over a review it shows the start page
/// without closing anything, and takes it away again on the next press.
fn start_page_button(s: &AppState, theme: &GuiTheme) -> El {
    let side = theme.fonts.small.line_height;
    let open = s.start_page_open && !s.queue.page.open;
    row()
        .key("btn-start-page")
        .role("button")
        .label("Home")
        .help(if open {
            "Back to the review"
        } else {
            "Show the start page"
        })
        .checked(open)
        .px(4.0)
        .py(4.0)
        .center()
        .radius(5.0)
        .fill(if open { theme.selected_bg } else { theme.panel })
        .border(
            1.0,
            if open {
                theme.accent
            } else {
                theme.border_subtle
            },
        )
        .on_press(|st: &mut AppState| {
            // Over the Review Queue page, Home is what shows next, not what is toggled.
            if st.queue.page.open {
                st.show_home_from_queue_page();
            } else {
                st.toggle_start_page();
            }
        })
        .child(
            icon(&HOME_ICON, side)
                .color(if open {
                    theme.accent
                } else {
                    theme.ink_secondary
                })
                .a11y_hidden(),
        )
}

/// A tray of stacked rows: the title bar's way to the Review Queue page.
static QUEUE_ICON: Icon = Icon {
    name: "glintdiff-review-queue",
    view: 15.0,
    body: concat!(
        r#"<path d="M2.5 3.5h10M2.5 7.5h10M2.5 11.5h6" stroke="currentColor" stroke-width="1" fill="none" stroke-linecap="round"/>"#,
        r#"<path d="M10.5 10.5l1.5 1.5 2-2.5" stroke="currentColor" stroke-width="1" fill="none" stroke-linecap="round" stroke-linejoin="round"/>"#
    ),
};

/// The Review Queue button beside Home: the page over whatever shows, and back again.
fn queue_page_button(s: &AppState, theme: &GuiTheme) -> El {
    let side = theme.fonts.small.line_height;
    let open = s.queue.page.open;
    row()
        .key("btn-review-queue")
        .role("button")
        .label("Review Queue")
        .help(if open {
            "Back (Esc)"
        } else {
            "Show the Review Queue (Q)"
        })
        .checked(open)
        .px(4.0)
        .py(4.0)
        .center()
        .radius(5.0)
        .fill(if open { theme.selected_bg } else { theme.panel })
        .border(
            1.0,
            if open {
                theme.accent
            } else {
                theme.border_subtle
            },
        )
        .on_press(|st: &mut AppState| st.toggle_review_queue_page())
        .child(
            icon(&QUEUE_ICON, side)
                .color(if open {
                    theme.accent
                } else {
                    theme.ink_secondary
                })
                .a11y_hidden(),
        )
}

fn render_toolbar(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    chrome_insets: ChromeInsets,
    system_dark: bool,
) -> El {
    // The branch under review: for a pull request, its head branch.
    let (branch, base) = match &s.workspace {
        Some(ws) => (
            review_title(&ws.context, s.external.pull_request.as_ref()),
            ws.context.base_ref.as_str(),
        ),
        None => ("—", "—"),
    };
    let progress = format!(
        "{}/{} reviewed · {} stale · {} notes",
        s.summary.reviewed_files,
        s.summary.total_files,
        s.summary.stale_files,
        s.summary.open_comments + s.summary.addressed_comments
    );

    let mode_btn = |id: &'static str, label: &'static str, target: DiffTarget| {
        let active = s.config.target == target;
        let t_clone = target.clone();
        row()
            .key(id)
            .px(8.0)
            .py(4.0)
            .radius(5.0)
            .fill(if active {
                theme.selected_bg
            } else {
                theme.panel
            })
            .border(
                1.0,
                if active {
                    theme.accent
                } else {
                    theme.border_subtle
                },
            )
            .on_press(move |st: &mut AppState| {
                st.close_start_page();
                st.set_target(t_clone.clone());
            })
            .child(text(label).font(theme.small(kit)).color(if active {
                theme.accent
            } else {
                theme.ink_secondary
            }))
    };

    let pill_btn = |id: &'static str, label: String, active: bool, on_click: fn(&mut AppState)| {
        row()
            .key(id)
            .px(8.0)
            .py(4.0)
            .radius(5.0)
            .fill(if active {
                theme.selected_bg
            } else {
                theme.panel
            })
            .border(
                1.0,
                if active {
                    theme.accent
                } else {
                    theme.border_subtle
                },
            )
            .on_press(on_click)
            .child(text(label).font(theme.small(kit)).color(if active {
                theme.accent
            } else {
                theme.ink_secondary
            }))
    };

    let view_btn =
        |id: &'static str, label: &'static str, active: bool, on_click: fn(&mut AppState)| {
            row()
                .key(id)
                .px(5.0)
                .py(2.0)
                .radius(4.0)
                .fill(if active {
                    theme.selected_bg
                } else {
                    theme.panel
                })
                .on_press(on_click)
                .child(text(label).font(theme.small(kit)).color(if active {
                    theme.accent
                } else {
                    theme.ink_secondary
                }))
        };

    let leading_inset = chrome_insets.leading.max(0.0);
    let trailing_inset = chrome_insets.trailing.max(0.0);
    let bar_min_h = chrome_insets.height.max(40.0);

    // The bar has three parts: the file navigator toggle at its left end, the side panel
    // toggle at its right end, and the controls between them. Only the controls wrap when
    // text is enlarged and give way when the window is narrow, so each toggle stays at its
    // end, on the side its panel opens on, and the window's own controls keep their insets.
    let wraps = chrome_wraps(theme);
    let mut frame = row()
        .key("top-toolbar")
        .w_full()
        .min_h(bar_min_h)
        .px(12.0)
        .py(6.0)
        .gap(8.0)
        .window_drag()
        .fill(theme.bar)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border);
    // Beside wrapped controls the toggles line up with the first line.
    frame = if wraps {
        frame.items_start()
    } else {
        frame.center_y()
    };

    // A full-height spacer would stretch a wrapped toolbar's first line to the whole bar.
    let spacer = move |e: El| if wraps { e.h(1.0) } else { e.h_full() };

    // Clear of the macOS window controls.
    if leading_inset > 0.0 {
        frame =
            frame.child(spacer(el().key("titlebar-leading-inset").w(leading_inset)).window_drag());
    }
    // The file navigator toggle and, while a review is open, the Home button beside it:
    // one group at the left end, so the page costs the controls no extra outer gap.
    let mut titlebar_panels = row()
        .key("titlebar-panels")
        .gap(2.0)
        .center_y()
        .window_drag()
        .child(toggle_button(SidePanel::Navigator, s, theme));
    if s.workspace.is_some() {
        titlebar_panels = titlebar_panels.child(start_page_button(s, theme));
    }
    // The Review Queue's button while the queue is on: off, `Q`, the palette and Home still
    // reach the page, and the title bar keeps its room for the review.
    if s.review_queue_enabled() || s.queue.page.open {
        titlebar_panels = titlebar_panels.child(queue_page_button(s, theme));
    }
    frame = frame.child(titlebar_panels);

    let mut bar = row()
        .key("toolbar-controls")
        .grow(1.0)
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .window_drag()
        // Controls that do not fit a narrow window are cut off here, not drawn under the
        // side panel toggle.
        .clip_rounded(0.0);

    bar = bar.child(
        row()
            .key("brand-badge")
            .px(8.0)
            .py(3.0)
            .radius(5.0)
            .fill(theme.accent)
            .cursor(Cursor::Pointer)
            .on_press(|st: &mut AppState| st.open_about_modal())
            .child(
                text("GlintDiff")
                    .font(theme.ui_semibold(kit))
                    .color(theme.on_accent),
            ),
    );
    if s.view() == WorkspaceView::Repo && !s.config.target.is_checked_out() {
        // A range is read from the object database: Repo View says it is read-only.
        let phrase = s
            .workspace
            .as_ref()
            .map(|ws| review_phrase(&ws.context))
            .unwrap_or_else(|| "review".to_string());
        bar = bar.child(
            row()
                .key("repo-snapshot-badge")
                .px(8.0)
                .py(4.0)
                .radius(5.0)
                .fill(theme.panel)
                .border(1.0, theme.border_subtle)
                .child(
                    text(format!("{phrase} snapshot · read-only"))
                        .font(theme.small(kit))
                        .color(theme.ink_secondary),
                ),
        );
    }
    bar = bar.child(
        text(format!("{branch} -> {base}"))
            .font(theme.ui_semibold(kit))
            .color(theme.ink),
    );
    // The worktree this window shows, when the repository has linked ones: a press opens the
    // Worktree Switcher.
    if let Some(badge) = s.worktree_badge() {
        bar = bar.child(
            row()
                .key("toolbar-worktree-badge")
                .px(8.0)
                .py(3.0)
                .radius(5.0)
                .fill(theme.selected_bg)
                .cursor(Cursor::Pointer)
                .on_press(|st: &mut AppState| st.open_worktree_switcher())
                .child(text(badge).font(theme.small(kit)).color(theme.accent)),
        );
    }
    // The review's pull request and primary issue, each a link.
    if let Some(pr) = &s.external.pull_request {
        bar = bar.child(
            link_label(format!("PR #{}", pr.number), Some(&pr.url), theme)
                .key("toolbar-pr-link")
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        );
    }
    if let Some(issue) = &s.external.primary_issue {
        bar = bar.child(
            link_label(issue.key.clone(), issue.url.as_deref(), theme)
                .key("toolbar-issue-link")
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        );
    }
    // The progress text takes the room that is left and is cut short before the links or
    // the controls after it are pushed out of the window (main's toolbar, unchanged). Repo
    // View has no diff to report on: its dirty summary chip and the view switcher take that
    // room, the switcher right-aligned, so no control to the right of it moves.
    let small_size = theme.fonts.small.size;
    let estimate = |chars: f32, padding: f32| small_size * 0.62 * chars + padding;
    let full_switch_width = if s.switcher_full_width > 0.0 {
        s.switcher_full_width
    } else {
        estimate(13.0, 16.0)
    };
    let one_word_width = if s.switcher_one_word_width > 0.0 {
        s.switcher_one_word_width
    } else {
        estimate(6.0, 10.0)
    };
    let chip_label = glintdiff_core::workspace_view::repo_chip_label(
        s.summary.total_files,
        s.summary.total_additions,
        s.summary.total_deletions,
    );
    let chip_width = if s.repo_chip_width > 0.0 {
        s.repo_chip_width
    } else {
        estimate(chip_label.chars().count() as f32, 16.0)
    };
    let repo = s.view() == WorkspaceView::Repo;
    // The room this area has, measured, whatever it holds.
    let free_room = s.toolbar_progress_width.max(0.0);
    let show_chip = repo && free_room >= chip_width + one_word_width + 8.0;
    let mut progress_area = row()
        .key("toolbar-progress")
        .grow(1.0)
        .min_w(if repo { one_word_width } else { 0.0 })
        .clip_rounded(0.0)
        .window_drag()
        .on_layout(|s: &mut AppState, [_, _, width, _]| s.toolbar_progress_width = width);
    if repo {
        if show_chip {
            progress_area = progress_area.child(
                row()
                    .key("repo-review-chip")
                    .px(8.0)
                    .py(4.0)
                    .radius(5.0)
                    .fill(theme.panel)
                    .border(1.0, theme.border_subtle)
                    .cursor(Cursor::Pointer)
                    .on_layout(|s: &mut AppState, [_, _, width, _]| s.repo_chip_width = width)
                    .on_press(|st: &mut AppState| {
                        st.switch_workspace_view(WorkspaceView::Review, None)
                    })
                    .child(
                        text(chip_label.clone())
                            .font(theme.small(kit))
                            .color(theme.info),
                    ),
            );
        }
        progress_area = progress_area.child(el().grow(1.0).min_w(0.0));
        let switcher_room = free_room - if show_chip { chip_width + 8.0 } else { 0.0 };
        if switcher_room >= full_switch_width {
            progress_area = progress_area.child(
                row()
                    .key("view-switcher")
                    .gap(1.0)
                    // The brackets and the labels sit on one baseline.
                    .center_y()
                    .on_layout(|s: &mut AppState, [_, _, width, _]| {
                        s.switcher_full_width = width;
                    })
                    .child(text("[").font(theme.small(kit)).color(theme.muted))
                    .child(view_btn(
                        "view-review",
                        WorkspaceView::Review.label(),
                        false,
                        |st| st.switch_workspace_view(WorkspaceView::Review, None),
                    ))
                    .child(text("|").font(theme.small(kit)).color(theme.muted))
                    .child(view_btn(
                        "view-repo",
                        WorkspaceView::Repo.label(),
                        true,
                        |st| st.switch_workspace_view(WorkspaceView::Repo, None),
                    ))
                    .child(text("]").font(theme.small(kit)).color(theme.muted)),
            );
        } else {
            progress_area = progress_area.child(
                row()
                    .key("view-switcher")
                    .px(5.0)
                    .py(2.0)
                    .radius(4.0)
                    .fill(theme.selected_bg)
                    .cursor(Cursor::Pointer)
                    .on_layout(|s: &mut AppState, [_, _, width, _]| {
                        s.switcher_one_word_width = width;
                    })
                    .on_press(|st: &mut AppState| {
                        st.switch_workspace_view(WorkspaceView::Review, None)
                    })
                    .child(
                        text(WorkspaceView::Repo.label())
                            .font(theme.small(kit))
                            .color(theme.accent),
                    ),
            );
        }
    } else {
        progress_area = progress_area.child(
            text(progress)
                .key("toolbar-progress-text")
                .truncate()
                .font(theme.small(kit))
                .color(theme.muted)
                .on_layout(|s: &mut AppState, [_, _, width, _]| {
                    s.toolbar_progress_text_width = width;
                }),
        );
    }
    bar = bar.child(progress_area);
    // A pull request review is not one of the checked-out branch's modes: it has its own
    // pill, and the mode buttons next to it go back to the checked-out branch.
    if !s.config.target.is_checked_out() {
        bar = bar.child(
            row()
                .key("mode-pull-request")
                .px(8.0)
                .py(4.0)
                .radius(5.0)
                .fill(theme.selected_bg)
                .border(1.0, theme.accent)
                .child(
                    text(s.config.target.label())
                        .font(theme.small(kit))
                        .color(theme.accent),
                ),
        );
    }
    bar = bar
        .child(mode_btn(
            "mode-branch",
            "Branch+WT",
            DiffTarget::BranchAndWorkingTree,
        ))
        .child(mode_btn(
            "mode-committed",
            "Committed",
            DiffTarget::CommittedOnly,
        ))
        .child(mode_btn(
            "mode-uncommitted",
            "Uncommitted",
            DiffTarget::UncommittedOnly,
        ))
        .child(mode_btn(
            "mode-since",
            "Since Review",
            DiffTarget::SinceLastReview,
        ))
        .child(pill_btn(
            "btn-layout",
            s.diff_layout.label().to_string(),
            false,
            |st| {
                st.close_start_page();
                st.close_review_queue_page();
                st.diff_layout = st.diff_layout.toggle();
            },
        ))
        .child(pill_btn(
            "btn-ws",
            "-w".to_string(),
            s.diff_opts.ignore_whitespace,
            |st| {
                st.close_start_page();
                st.close_review_queue_page();
                st.toggle_whitespace();
            },
        ))
        .child(
            row()
                .key("btn-theme")
                .px(8.0)
                .py(4.0)
                .gap(6.0)
                .center_y()
                .radius(5.0)
                .fill(if s.theme_picker_open {
                    theme.selected_bg
                } else {
                    theme.panel
                })
                .border(
                    1.0,
                    if s.theme_picker_open {
                        theme.accent
                    } else {
                        theme.border_subtle
                    },
                )
                .on_press(move |st: &mut AppState| {
                    if st.theme_picker_open {
                        st.cancel_theme_picker();
                    } else {
                        st.open_theme_picker(system_dark);
                    }
                })
                .child(el().w(8.0).h(8.0).radius(4.0).fill(theme.accent))
                .child(
                    text(format!("{} ▾", theme.short_label))
                        .font(theme.small(kit))
                        .color(if s.theme_picker_open {
                            theme.accent
                        } else {
                            theme.ink_secondary
                        }),
                ),
        )
        .child(
            row()
                .key("btn-palette")
                .px(8.0)
                .py(4.0)
                .radius(5.0)
                .fill(if s.palette_open {
                    theme.selected_bg
                } else {
                    theme.panel
                })
                .border(
                    1.0,
                    if s.palette_open {
                        theme.accent
                    } else {
                        theme.border_subtle
                    },
                )
                .on_press(|st: &mut AppState, tx: &mut Tx| {
                    if st.palette_open {
                        st.palette_open = false;
                    } else {
                        st.open_palette();
                        tx.focus_when_shown(PALETTE_INPUT_KEY, false);
                    }
                })
                .child(text("⌘K").font(theme.small(kit)).color(if s.palette_open {
                    theme.accent
                } else {
                    theme.ink_secondary
                })),
        )
        .child(
            row()
                .key("btn-settings")
                .px(8.0)
                .py(4.0)
                .radius(5.0)
                .cursor(Cursor::Pointer)
                .fill(if s.settings.open {
                    theme.selected_bg
                } else {
                    theme.panel
                })
                .border(
                    1.0,
                    if s.settings.open {
                        theme.accent
                    } else {
                        theme.border_subtle
                    },
                )
                .on_press(|st: &mut AppState| {
                    if st.settings.open {
                        st.cancel_settings();
                    } else {
                        st.open_settings();
                    }
                })
                .child(text("⚙").font(theme.small(kit)).color(if s.settings.open {
                    theme.accent
                } else {
                    theme.ink_secondary
                })),
        );

    frame = frame
        .child(wrap_when_enlarged(bar, theme))
        .child(toggle_button(SidePanel::Inspector, s, theme));
    // Clear of the caption buttons Rune draws at this end on Windows and Linux.
    if trailing_inset > 0.0 {
        frame = frame
            .child(spacer(el().key("titlebar-trailing-inset").w(trailing_inset)).window_drag());
    }
    frame
}

/// The banner of Browse-at-Ref: what is read, that it is read-only, and the one step back.
fn render_browse_banner(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let browse = s.browse_ref()?;
    Some(
        row()
            .key("browse-ref-banner")
            .w_full()
            .px(12.0)
            .py(6.0)
            .gap(10.0)
            .center_y()
            .fill(theme.info.alpha(0.18))
            .border_sides([0.0, 0.0, 1.0, 0.0], theme.info)
            .child(
                text(browse.banner())
                    .font(theme.ui_semibold(kit))
                    .color(theme.info),
            )
            .child(el().grow(1.0))
            .child(
                row()
                    .key("browse-ref-return")
                    .px(8.0)
                    .py(3.0)
                    .radius(4.0)
                    .fill(theme.selected_bg)
                    .cursor(Cursor::Pointer)
                    .on_press(|st: &mut AppState| st.return_to_working_tree())
                    .child(
                        text("Return to working tree")
                            .font(theme.small(kit))
                            .color(theme.accent),
                    ),
            ),
    )
}

fn render_dirty_banner(theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .key("dirty-banner")
        .w_full()
        .px(12.0)
        .py(6.0)
        .gap(10.0)
        .center_y()
        .fill(theme.warn.alpha(0.22))
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.warn)
        .child(
            text("Changes detected — press r to reload")
                .font(theme.ui_semibold(kit))
                .color(theme.warn),
        )
        .child(el().grow(1.0))
        .child(
            row()
                .key("btn-reload-now")
                .px(8.0)
                .py(3.0)
                .radius(4.0)
                .fill(theme.warn)
                .on_press(|st: &mut AppState| st.reload_repo())
                .child(text("Reload").font(theme.small(kit)).color(theme.on_accent)),
        )
}

/// Repo View's navigator header: the file count, the path filter and the language and
/// generated chips. It lives in one function so the `Files | Commits` sub-view can sit beside
/// it without reworking this header.
fn repo_tree_filter_header(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let summary = s
        .tree_filter_summary()
        .map(str::to_string)
        .unwrap_or_else(|| format!("{} files", s.repo_files_shown().len()));
    let language = s
        .tree_filters
        .language
        .clone()
        .unwrap_or_else(|| "All languages".to_string());
    let chip = |key: &'static str, label: String, active: bool| {
        row()
            .key(key)
            .px(6.0)
            .py(2.0)
            .radius(4.0)
            .cursor(Cursor::Pointer)
            .fill(if active { theme.selected_bg } else { theme.bar })
            .border(
                1.0,
                if active {
                    theme.accent
                } else {
                    theme.border_subtle
                },
            )
            .child(text(label).font(theme.small(kit)).color(if active {
                theme.accent
            } else {
                theme.muted
            }))
    };
    col()
        .w_full()
        .gap(5.0)
        .child(
            row()
                .w_full()
                .center_y()
                .child(text(summary).font(theme.mono_small(kit)).color(theme.muted)),
        )
        .child(
            col().key(crate::TREE_FILTER_INPUT_KEY).w_full().child(
                TextInput::new(&s.tree_filter_path)
                    .label("Filter repository files by path")
                    .placeholder("Filter paths…")
                    .width(None)
                    .on_edit(|st: &mut AppState| &mut st.tree_filter_path)
                    .on_change(|st: &mut AppState, _| st.sync_tree_filter_path())
                    .build(kit),
            ),
        )
        .child(
            wrap_when_enlarged(row().w_full().gap(4.0), theme)
                .child(
                    chip("chip-language", language, s.tree_filters.language.is_some())
                        .on_press(|st: &mut AppState| st.cycle_tree_language()),
                )
                .child(
                    chip(
                        "chip-generated",
                        "Hide generated".to_string(),
                        s.tree_filters.hide_generated,
                    )
                    .on_press(|st: &mut AppState| st.toggle_hide_generated()),
                ),
        )
}

fn render_navigator(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    if s.history_is_commits() {
        return crate::history_ui::render_navigator(s, theme, kit);
    }
    if s.branches_shown() {
        return crate::branches_ui::render_navigator(s, theme, kit);
    }
    let filter_pill = |id: &'static str, f: NavFilter| {
        let active = s.nav_filter == f;
        row()
            .key(id)
            .px(6.0)
            .py(2.0)
            .radius(4.0)
            .fill(if active { theme.selected_bg } else { theme.bar })
            .on_press(move |st: &mut AppState| st.nav_filter = f)
            .child(text(f.label()).font(theme.small(kit)).color(if active {
                theme.accent
            } else {
                theme.muted
            }))
    };

    let scope_pill = |id: &'static str, sc: NavScope| {
        let active = s.nav_scope == sc;
        row()
            .key(id)
            .px(7.0)
            .py(2.0)
            .radius(4.0)
            .cursor(Cursor::Pointer)
            .fill(if active { theme.selected_bg } else { theme.bar })
            .border(
                1.0,
                if active {
                    theme.accent
                } else {
                    theme.border_subtle
                },
            )
            .on_press(move |st: &mut AppState| st.set_nav_scope(sc))
            .child(text(sc.label()).font(theme.small(kit)).color(if active {
                theme.accent
            } else {
                theme.muted
            }))
    };

    let mut header = col()
        .w_full()
        .padding(8.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle);
    if s.view() == WorkspaceView::Repo {
        // `Files | Commits | Branches`: the navigator's three lists. The commits and branches
        // lists have their own headers.
        let sub = |id: &'static str, label: &'static str, target: HistorySubView| {
            let active = s.history.sub_view == target;
            let mut el = text(label)
                .key(id)
                .px(7.0)
                .py(2.0)
                .radius(4.0)
                .font(theme.small(kit))
                .color(if active { theme.accent } else { theme.muted });
            if active {
                el = el.fill(theme.selected_bg);
            }
            el.cursor(Cursor::Pointer)
                .on_press(move |st: &mut AppState| {
                    if st.history.sub_view != target {
                        st.select_history_subview(target);
                    }
                })
        };
        header = header.child(
            row()
                .w_full()
                .gap(4.0)
                .center_y()
                .child(sub("nav-files", "Files", HistorySubView::Files))
                .child(sub("nav-commits", "Commits", HistorySubView::Commits))
                .child(sub("nav-branches", "Branches", HistorySubView::Branches)),
        );
    }
    header = header.child(if s.view() == WorkspaceView::Review {
        wrap_when_enlarged(row().w_full().gap(4.0).center_y(), theme)
            .child(scope_pill("scope-changed", NavScope::Changed))
            .child(scope_pill("scope-all", NavScope::AllFiles))
            .child(el().grow(1.0))
            .child(if s.nav_scope == NavScope::Changed {
                row()
                    .key("btn-nav-mode")
                    .px(6.0)
                    .py(2.0)
                    .radius(4.0)
                    .cursor(Cursor::Pointer)
                    .fill(theme.bar)
                    .on_press(|st: &mut AppState| st.nav_mode = st.nav_mode.next())
                    .child(
                        text(s.nav_mode.label())
                            .font(theme.small(kit))
                            .color(theme.ink_secondary),
                    )
            } else {
                text(format!("{} files", s.repo_files.len()))
                    .font(theme.mono_small(kit))
                    .color(theme.muted)
            })
    } else {
        repo_tree_filter_header(s, theme, kit)
    });

    if s.nav_scope == NavScope::Changed {
        header = header.child(
            wrap_when_enlarged(row().w_full().gap(4.0), theme)
                .child(filter_pill("flt-all", NavFilter::All))
                .child(filter_pill("flt-unrev", NavFilter::UnreviewedOnly))
                .child(filter_pill("flt-stale", NavFilter::FlaggedOrStaleOnly)),
        );
    }

    let list = col().w_full().padding(6.0).gap(2.0);
    let (rows, version) = s.nav_rows_versioned();
    let tree = s.nav_scope == NavScope::AllFiles || s.nav_mode == NavViewMode::DirectoryTree;
    let list = if rows.is_empty() {
        list.child(
            text(
                if s.nav_scope == NavScope::AllFiles && s.is_listing_repo_files() {
                    "Listing repository files..."
                } else if s.nav_scope == NavScope::AllFiles {
                    "No repository files found."
                } else {
                    s.no_changes_text()
                },
            )
            .padding(8.0)
            .font(theme.small(kit))
            .color(theme.muted),
        )
    } else {
        // One row of text and its padding, until the row has been laid out.
        let estimate = theme.fonts.small.line_height + if tree { 8.0 } else { 10.0 };
        let (theme, kit) = (theme.clone(), kit.clone());
        let keys = rows.clone();
        list.key("nav-rows")
            .growth(rows_land_at_once())
            .virtual_rows(
                rows.len(),
                estimate,
                move |st: &AppState, index| Cow::Owned(keys.key(index, &st.entries)),
                move |st: &AppState, index| nav_row_el(st, &rows, index, &theme, &kit),
            )
            .virtual_rows_version(version)
            // A change of order or of filter leaves the list where it is scrolled to: it
            // does not follow one of its rows to the row's new place.
            .no_scroll_anchor()
            .on_visible_rows(|st: &mut AppState, in_view| {
                st.set_nav_rows_in_view(in_view);
                // Nothing the view draws depends on it.
                false
            })
    };

    let pane = col()
        .key(NAV_PANE_KEY)
        .w(s.nav_width)
        .h_full()
        .fill(theme.panel)
        .border_sides([0.0, 1.0, 0.0, 0.0], theme.border)
        .child(header)
        .child(
            kit.scroll_bar(
                col()
                    .key(NAV_SCROLL_KEY)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(list),
            ),
        );
    pane_region(pane, FocusPane::Files, "File navigator", s, theme)
}

/// Row `index` of the file navigator. What a row shows is read from `entries` here, when
/// the row is built, so a value that changes in place shows on the next frame.
fn nav_row_el(s: &AppState, rows: &NavRows, index: usize, theme: &GuiTheme, kit: &Kit) -> El {
    match rows.get(index) {
        Some(NavRow::Bucket {
            bucket,
            count,
            collapsed,
        }) => {
            let bucket = *bucket;
            let arrow = if *collapsed { "▸" } else { "▾" };
            let heading_color = if bucket == TriageBucket::StaleOrFlagged {
                theme.warn
            } else {
                theme.muted
            };
            let heading = row()
                .key(format!("bucket-{}", bucket.label()))
                .w_full()
                .px(6.0)
                .py(4.0)
                .radius(4.0)
                .on_press(move |st: &mut AppState| {
                    if !st.collapsed_buckets.remove(&bucket) {
                        st.collapsed_buckets.insert(bucket);
                    }
                })
                .child(
                    text(format!("{arrow} {} ({count})", bucket.label()))
                        .font(theme.section_heading(kit))
                        .color(heading_color),
                );
            nav_cursor_mark(heading, s, &NavHeading::Bucket(bucket), theme)
        }
        Some(NavRow::Entry { entry }) => match s.entries.get(*entry) {
            Some(entry) => render_file_row(entry, s.selected_path.as_deref(), theme, kit),
            None => el(),
        },
        Some(NavRow::Tree {
            row: tree,
            entry,
            badge,
        }) => {
            let entry = entry.and_then(|index| s.entries.get(index));
            let tree_row =
                render_tree_row(tree, entry, *badge, s.selected_path.as_deref(), theme, kit);
            match tree {
                FlatTreeRow::Dir { dir_path, .. } => {
                    nav_cursor_mark(tree_row, s, &NavHeading::Dir(dir_path.clone()), theme)
                }
                FlatTreeRow::File { .. } => tree_row,
            }
        }
        None => el(),
    }
}

/// Marks the heading or folder the navigator's cursor rests on, while the navigator has the
/// keyboard. (On a file the cursor is the selection, which the file's row shows.)
fn nav_cursor_mark(row: El, s: &AppState, heading: &NavHeading, theme: &GuiTheme) -> El {
    if s.focused_pane() == FocusPane::Files && s.nav_cursor_is_on(heading) {
        row.fill(theme.selected_bg).border(1.0, theme.border_focus)
    } else {
        row
    }
}

/// A folder or a file of the directory tree. `entry` is the changed file a file row is.
fn render_tree_row(
    tree_row: &FlatTreeRow,
    entry: Option<&glintdiff_core::ReviewedFileEntry>,
    badge: Option<TreeBadge>,
    selected_path: Option<&str>,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    match tree_row {
        FlatTreeRow::Dir {
            dir_path,
            display_name,
            depth,
            is_collapsed,
            has_changes,
            file_count,
            ..
        } => {
            let (has_changes, depth) = (*has_changes, *depth);
            let arrow = if *is_collapsed { "▸" } else { "▾" };
            let dir_key = dir_path.clone();
            let indent = 6.0 + (depth as f32) * 14.0;
            let mut dir_el = row()
                .key(format!("tree-dir-{dir_path}"))
                .w_full()
                .pl(indent)
                .pr(8.0)
                .py(4.0)
                .gap(5.0)
                .radius(4.0)
                .center_y()
                .cursor(Cursor::Pointer)
                .on_press(move |st: &mut AppState| st.toggle_dir_collapsed(&dir_key))
                .child(text(arrow).font(theme.mono_small(kit)).color(theme.muted))
                .child(
                    col().grow(1.0).min_w(0.0).clip_rounded(0.0).child(
                        text(display_name.clone())
                            .truncate()
                            .font(theme.small(kit))
                            .color(if has_changes {
                                theme.ink
                            } else {
                                theme.ink_secondary
                            }),
                    ),
                );
            if has_changes {
                dir_el = dir_el.child(text("●").font(theme.mono_small(kit)).color(theme.accent));
            }
            dir_el.child(
                text(format!("{file_count}"))
                    .font(theme.mono_small(kit))
                    .color(theme.muted),
            )
        }
        FlatTreeRow::File {
            path, name, depth, ..
        } => {
            let is_selected = selected_path == Some(path.as_str());
            let indent = 16.0 + (*depth as f32) * 14.0;
            let path_owned = path.clone();

            let mut frow = row()
                .key(format!("tree-file-{path}"))
                .w_full()
                .pl(indent)
                .pr(8.0)
                .py(4.0)
                .gap(5.0)
                .radius(5.0)
                .center_y()
                .cursor(Cursor::Pointer)
                .fill(if is_selected {
                    theme.selected_bg
                } else {
                    theme.panel
                })
                .on_press(move |st: &mut AppState| {
                    st.diff_opts.expanded_gaps.clear();
                    st.diff_opts.expand_all_context = false;
                    st.open_repo_file(&path_owned, false);
                });

            if let Some(e) = entry {
                frow = frow.child(
                    text(e.status.badge())
                        .font(theme.mono_small(kit))
                        .color(derived_status_color(e.status, theme)),
                );
                frow = match badge {
                    Some(badge) => {
                        frow.child(text(badge.label()).font(theme.mono_small(kit)).color(
                            if badge == TreeBadge::Deleted || badge == TreeBadge::Untracked {
                                theme.crit
                            } else {
                                theme.accent
                            },
                        ))
                    }
                    None => frow,
                };
            } else {
                frow = match badge {
                    Some(badge) => {
                        frow.child(text(badge.label()).font(theme.mono_small(kit)).color(
                            if badge == TreeBadge::Deleted {
                                theme.crit
                            } else {
                                theme.accent
                            },
                        ))
                    }
                    None => frow.child(text("·").font(theme.mono_small(kit)).color(theme.muted)),
                };
            }

            frow = frow.child(col().grow(1.0).min_w(0.0).clip_rounded(0.0).child(
                text(name.clone()).truncate().font(theme.small(kit)).color(
                    if entry.is_some() || is_selected {
                        theme.ink
                    } else {
                        theme.ink_secondary
                    },
                ),
            ));

            if let Some(e) = entry {
                frow = frow.children(change_labels(&e.stat, theme, kit));
            }
            frow
        }
    }
}

fn render_file_row(
    entry: &glintdiff_core::ReviewedFileEntry,
    selected_path: Option<&str>,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let is_selected = selected_path == Some(entry.stat.path.as_str());
    let path_owned = entry.stat.path.clone();
    let status_color = derived_status_color(entry.status, theme);

    let mut r = row()
        .key(format!("file-row-{}", entry.stat.path))
        .w_full()
        .px(8.0)
        .py(5.0)
        .gap(6.0)
        .radius(5.0)
        .center_y()
        .fill(if is_selected {
            theme.selected_bg
        } else {
            theme.panel
        })
        .on_press(move |st: &mut AppState| {
            st.diff_opts.expanded_gaps.clear();
            st.diff_opts.expand_all_context = false;
            st.select_file(&path_owned);
        })
        .child(
            text(entry.status.badge())
                .font(theme.mono_small(kit))
                .color(status_color),
        )
        .child(
            text(entry.stat.kind.badge())
                .font(theme.mono_small(kit))
                .color(theme.muted),
        )
        .child(
            col().grow(1.0).min_w(0.0).clip_rounded(0.0).child(
                text(entry.stat.path.clone())
                    .truncate()
                    .font(theme.small(kit))
                    .color(theme.ink),
            ),
        );

    let notes = entry.open_comments + entry.addressed_comments;
    if notes > 0 {
        r = r.child(
            text(format!("[{notes}]"))
                .font(theme.mono_small(kit))
                .color(theme.accent),
        );
    }

    r.children(change_labels(&entry.stat, theme, kit))
}

/// Element key of the label a pane header shows while another file, or another version of
/// the file in the pane, is on its way.
pub const LOADING_LABEL_KEY: &str = "main-pane-loading";
/// Key of the list of rows of the diff: one selection of code.
pub const DIFF_ROWS_KEY: &str = "diff-rows";
/// Key of the list of lines of the Source view: one selection of code.
pub const SOURCE_ROWS_KEY: &str = "source-rows";

/// "Loading <file>..." for the header of the main pane, which keeps showing what it has until
/// the file that was asked for arrives. The name only: the navigator shows the whole path on
/// the selected row, and the header's room belongs to the path of the file in the pane.
fn loading_label(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let load = s.pending_load()?;
    let name = load.path.rsplit('/').next().unwrap_or(&load.path);
    Some(
        row()
            .key(LOADING_LABEL_KEY)
            .px(6.0)
            .py(2.0)
            .radius(4.0)
            .fill(theme.bar)
            .border(1.0, theme.border_subtle)
            .child(
                text(format!("Loading {name}..."))
                    .font(theme.small(kit))
                    .color(theme.ink_secondary),
            ),
    )
}

fn render_diff_pane(s: &AppState, theme: &GuiTheme, kit: &Kit, syn: &SyntaxTheme) -> El {
    if s.view() == WorkspaceView::Repo && s.history.inspector.is_some() {
        return crate::history_ui::render_inspector(s, theme, kit, syn);
    }
    if s.main_view_mode == MainViewMode::Source
        && let Some(ref sv) = s.source_view
    {
        return render_source_pane(s, sv, theme, kit, syn);
    }

    let Some(focused) = &s.focused else {
        let hint = match s.pending_load() {
            Some(load) => format!("Loading {}...", load.path),
            None => "Select a changed file from the navigator to inspect its diff.".to_string(),
        };
        let pane = col()
            .key(MAIN_PANE_EMPTY_KEY)
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .padding(24.0)
            .child(text(hint).font(theme.ui(kit)).color(theme.muted));
        return pane_region(pane, FocusPane::Diff, "Diff", s, theme);
    };

    let reviewed = focused.file_status == DerivedStatus::Reviewed;
    // A submodule pointer has no file behind it: the header offers nothing that needs one.
    let has_file = !focused.stat.is_submodule();
    let file_header =
        row()
            .key("diff-file-header")
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(8.0)
            .center_y()
            .fill(theme.panel)
            .border_sides([0.0, 0.0, 1.0, 0.0], theme.border)
            .child(
                col().grow(1.0).min_w(0.0).clip_rounded(0.0).child(
                    text(focused.stat.path.clone())
                        .truncate()
                        .font(theme.mono(kit))
                        .color(theme.ink),
                ),
            )
            .children(loading_label(s, theme, kit))
            .child(
                text(if has_file {
                    format!(
                        "+{} -{} · {}/{} hunks",
                        focused.diff.additions,
                        focused.diff.deletions,
                        focused.hunk_progress.reviewed_hunks,
                        focused.hunk_progress.total_hunks
                    )
                } else {
                    "Submodule".to_string()
                })
                .font(theme.small(kit))
                .color(theme.muted),
            )
            .child(
                row()
                    .key("btn-file-comment")
                    .px(8.0)
                    .py(4.0)
                    .radius(5.0)
                    .fill(theme.bar)
                    .border(1.0, theme.border_subtle)
                    .on_press(|st: &mut AppState, tx: &mut Tx| {
                        st.open_composer(None, None);
                        tx.focus_when_shown(COMPOSER_INPUT_KEY, false);
                    })
                    .child(text("+ Comment").font(theme.small(kit)).color(theme.ink)),
            )
            .children(has_file.then(|| {
                row()
                    .key("btn-view-source")
                    .px(8.0)
                    .py(4.0)
                    .radius(5.0)
                    .fill(theme.bar)
                    .border(1.0, theme.border_subtle)
                    .cursor(Cursor::Pointer)
                    .on_press(|st: &mut AppState| st.toggle_diff_source_mode())
                    .child(text("Source").font(theme.small(kit)).color(theme.ink))
            }))
            .children(crate::preview::toggle_button(s, theme, kit))
            .children(has_file.then(|| {
                row()
                    .key("btn-full-ctx")
                    .px(8.0)
                    .py(4.0)
                    .radius(5.0)
                    .fill(if s.diff_opts.expand_all_context {
                        theme.selected_bg
                    } else {
                        theme.bar
                    })
                    .border(1.0, theme.border_subtle)
                    .on_press(|st: &mut AppState| st.toggle_full_context())
                    .child(text("Full File").font(theme.small(kit)).color(theme.ink))
            }))
            .child(
                row()
                    .key("btn-jump-back")
                    .px(6.0)
                    .py(4.0)
                    .radius(5.0)
                    .fill(theme.bar)
                    .border(1.0, theme.border_subtle)
                    .on_press(|st: &mut AppState, tx: &mut Tx| st.jump_back(Some(tx)))
                    .child(text("←").font(theme.small(kit)).color(
                        if s.jump_history.can_go_back() {
                            theme.ink
                        } else {
                            theme.muted
                        },
                    )),
            )
            .child(
                row()
                    .key("btn-jump-forward")
                    .px(6.0)
                    .py(4.0)
                    .radius(5.0)
                    .fill(theme.bar)
                    .border(1.0, theme.border_subtle)
                    .on_press(|st: &mut AppState, tx: &mut Tx| st.jump_forward(Some(tx)))
                    .child(text("→").font(theme.small(kit)).color(
                        if s.jump_history.can_go_forward() {
                            theme.ink
                        } else {
                            theme.muted
                        },
                    )),
            )
            // No Editor button in a pull request review (the file on disk is another version)
            // or at a path that is a submodule now (what is on disk there is its directory).
            .children(
                (!s.shows_submodule_path() && s.config.target.is_checked_out()).then(|| {
                    row()
                        .key("btn-open-editor")
                        .px(8.0)
                        .py(4.0)
                        .radius(5.0)
                        .fill(theme.bar)
                        .border(1.0, theme.border_subtle)
                        .on_press(|st: &mut AppState| {
                            let ln = st.active_diff_cursor.map(|(_, l, _)| l).unwrap_or(1);
                            st.open_in_editor(ln);
                        })
                        .child(text("Editor").font(theme.small(kit)).color(theme.ink))
                }),
            )
            .child(
                row()
                    .key("btn-mark-reviewed")
                    .px(10.0)
                    .py(4.0)
                    .radius(5.0)
                    .fill(if reviewed { theme.good } else { theme.accent })
                    .on_press(|st: &mut AppState| st.toggle_focused_file_reviewed())
                    .child(
                        text(if reviewed {
                            "✓ Reviewed"
                        } else {
                            "Mark Reviewed"
                        })
                        .font(theme.small(kit))
                        .color(theme.on_accent),
                    ),
            );

    let mut content = main_content("diff-content", 6.0);

    // A submodule pointer change comes first: what moved, with both commit ids in full. A
    // row that is a pointer only ends there, with its comments: it has no lines.
    content = content.children(pointer_card(&focused.stat, theme, kit));
    if !has_file {
        // The pointer card says all there is to say.
    } else if focused.diff.is_binary {
        content = content.child(
            text(format!(
                "Binary file ({} -> {} bytes)",
                focused.blobs.old_size, focused.blobs.new_size
            ))
            .font(theme.ui(kit))
            .color(theme.muted),
        );
        content = content.children(crate::preview::placeholder_notes(s, theme, kit));
    } else if focused.diff.truncated {
        let path_owned = focused.stat.path.clone();
        content = content.child(
            row()
                .gap(10.0)
                .center_y()
                .child(
                    text(format!(
                        "Large file not loaded (> 2 MiB: {} / {} bytes).",
                        focused.blobs.old_size, focused.blobs.new_size
                    ))
                    .font(theme.ui(kit))
                    .color(theme.warn),
                )
                .child(
                    row()
                        .key("btn-load-anyway")
                        .px(8.0)
                        .py(4.0)
                        .radius(5.0)
                        .fill(theme.accent)
                        .on_press(move |st: &mut AppState| {
                            st.load_whole(&path_owned, MainViewMode::Diff)
                        })
                        .child(
                            text("Load anyway")
                                .font(theme.small(kit))
                                .color(theme.on_accent),
                        ),
                ),
        );
    }
    if focused.has_no_lines() {
        // Under the notice: every comment of the row, whatever it is anchored to, because
        // there is no line to show one under. These are the comments of one file, so they
        // are children of the pane and not rows of its list: the list keeps one key for
        // all files, and Rune would ease it down from where the last file's rows were.
        for c in &focused.comments {
            content = content.child(render_inline_comment_card(
                s,
                c,
                theme,
                kit,
                syn,
                CardPlace::Diff,
            ));
        }
        // GitHub's threads on the file after them, each with why it is not on a line.
        for placed in s.threads_in_pane() {
            let Some(thread) = s.pr_threads().get(placed.index) else {
                continue;
            };
            let shown = glintdiff_core::review_threads::ShownThread {
                thread,
                copy_of: placed.copy_of,
            };
            content = content.child(crate::github_ui::render_thread_card(
                s,
                shown,
                Some(placed.place),
                theme,
                kit,
                syn,
                CardPlace::Diff,
            ));
        }
    } else {
        // File comments, hunks, their lines and the comments under lines: one list of rows,
        // built for the part of it in view.
        content = content.children(diff_rows_list(s, theme, kit, syn));
    }

    let pane = col()
        .key(MAIN_PANE_KEY)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(theme.bg)
        .child(wrap_when_enlarged(file_header, theme))
        .child(if s.preview.active {
            crate::preview::render_body(s, theme, kit, syn)
        } else {
            kit.scroll_bar(crate::preview::track_text_scroll(
                col()
                    .key("diff-scroll")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(content),
                s,
            ))
        });
    pane_region(pane, FocusPane::Diff, "Diff", s, theme)
}

/// The find bar above the Source view: its query, how many matches there are, and the
/// buttons that walk them. The field keeps the keyboard; `find_key` answers `Enter` and `Esc`
/// from the field as well.
fn render_find_bar(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let input = TextInput::new(&s.find_input)
        .label("Find in file")
        .placeholder("Find in file…")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.find_input)
        .on_change(|st: &mut AppState, _| st.sync_find_input())
        .build(kit);
    let count = s
        .find
        .as_ref()
        .map(|find| find.count_label())
        .unwrap_or_default();
    let options = s
        .find
        .as_ref()
        .map(|find| find.query.options)
        .unwrap_or_default();
    let chip = |key: &'static str, label: &'static str, on: bool| {
        row()
            .key(key)
            .px(6.0)
            .py(2.0)
            .radius(4.0)
            .cursor(Cursor::Pointer)
            .fill(if on { theme.selected_bg } else { theme.bar })
            .border(
                1.0,
                if on {
                    theme.accent
                } else {
                    theme.border_subtle
                },
            )
            .child(text(label).font(theme.mono_small(kit)).color(if on {
                theme.accent
            } else {
                theme.muted
            }))
    };
    let button = |key: &'static str, label: &'static str, previous: bool| {
        row()
            .key(key)
            .px(7.0)
            .py(2.0)
            .radius(4.0)
            .cursor(Cursor::Pointer)
            .fill(theme.bar)
            .border(1.0, theme.border_subtle)
            .on_press(move |st: &mut AppState| {
                if let Some(find) = &mut st.find {
                    if previous {
                        find.previous_match();
                    } else {
                        find.next_match();
                    }
                }
                st.reveal_find_match();
            })
            .child(text(label).font(theme.small(kit)).color(theme.ink))
    };
    row()
        .w_full()
        .px(12.0)
        .py(5.0)
        .gap(8.0)
        .center_y()
        .fill(theme.panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border)
        .on_key_preview(crate::find_key)
        .child(text("⌕").font(theme.ui_semibold(kit)).color(theme.muted))
        .child(
            col()
                .key(crate::FIND_INPUT_KEY)
                .grow(1.0)
                .min_w(0.0)
                .child(input),
        )
        .child(text(count).font(theme.mono_small(kit)).color(theme.muted))
        .child(
            chip("find-regex", ".*", options.regex)
                .on_press(|st: &mut AppState| crate::toggle_find_option(st, true)),
        )
        .child(
            chip("find-case", "Aa", options.case_sensitive)
                .on_press(|st: &mut AppState| crate::toggle_find_option(st, false)),
        )
        .child(button("find-prev", "↑", true))
        .child(button("find-next", "↓", false))
        .child(
            row()
                .key("find-close")
                .px(7.0)
                .py(2.0)
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .on_press(|st: &mut AppState| st.close_find())
                .child(text("×").font(theme.small(kit)).color(theme.muted)),
        )
}

fn render_source_pane(
    s: &AppState,
    sv: &glintdiff_core::SourceFileView,
    theme: &GuiTheme,
    kit: &Kit,
    syn: &SyntaxTheme,
) -> El {
    let is_changed = s.entries.iter().any(|e| e.stat.path == sv.path);
    let (lines, lines_version) = s.source_lines_versioned();
    let line_count = lines.len();

    let mut header = row()
        .key("source-file-header")
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .fill(theme.panel)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border)
        .child(
            row()
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .fill(theme.selected_bg)
                .border(1.0, theme.accent)
                .child(
                    text("SOURCE")
                        .font(theme.mono_small(kit))
                        .color(theme.accent),
                ),
        )
        .child(
            col().grow(1.0).min_w(0.0).clip_rounded(0.0).child(
                text(sv.path.clone())
                    .truncate()
                    .font(theme.mono(kit))
                    .color(theme.ink),
            ),
        )
        .children(loading_label(s, theme, kit))
        .child(
            text(format!("{line_count} lines · {} B", sv.blob.size))
                .font(theme.small(kit))
                .color(theme.muted),
        );

    if is_changed && s.view() == WorkspaceView::Review {
        header = header.child(
            row()
                .key("btn-view-diff")
                .px(8.0)
                .py(4.0)
                .radius(5.0)
                .fill(theme.selected_bg)
                .border(1.0, theme.accent)
                .cursor(Cursor::Pointer)
                .on_press(|st: &mut AppState| st.toggle_diff_source_mode())
                .child(text("Diff").font(theme.small(kit)).color(theme.accent)),
        );
    }
    if s.view() == WorkspaceView::Repo {
        let (label, color, fill) = if s.blame.shown {
            ("Blame on", theme.on_accent, theme.accent)
        } else {
            ("Blame", theme.ink, theme.bar)
        };
        let mut button = row()
            .key("btn-source-blame")
            .px(8.0)
            .py(4.0)
            .radius(5.0)
            .fill(fill)
            .border(1.0, theme.border_subtle)
            .cursor(Cursor::Pointer)
            .help(if s.blame.shown {
                "Hide the blame gutter (B)"
            } else {
                "Show who last changed each line (B)"
            })
            .on_press(|st: &mut AppState| st.toggle_blame())
            .child(text(label).font(theme.small(kit)).color(color));
        if !s.blame.shown {
            button = button.fill(theme.bar);
        }
        header = header.child(button);
    }
    header = header.children(crate::preview::toggle_button(s, theme, kit));

    if s.config.target.is_checked_out() {
        header = header.child(
            row()
                .key("btn-source-editor")
                .px(8.0)
                .py(4.0)
                .radius(5.0)
                .fill(theme.bar)
                .border(1.0, theme.border_subtle)
                .cursor(Cursor::Pointer)
                .on_press(|st: &mut AppState| st.open_in_editor(1))
                .child(text("Editor").font(theme.small(kit)).color(theme.ink)),
        );
    }

    let mut content = main_content("source-content", 0.0);

    if sv.blob.is_binary {
        content = content.child(
            text(format!("Binary file ({} bytes)", sv.blob.size))
                .font(theme.ui(kit))
                .color(theme.muted),
        );
        content = content.children(crate::preview::placeholder_notes(s, theme, kit));
    } else if sv.blob.truncated {
        let path_owned = sv.path.clone();
        content = content.child(
            row()
                .gap(10.0)
                .center_y()
                .child(
                    text(format!(
                        "Large file not loaded (> 2 MiB: {} bytes).",
                        sv.blob.size
                    ))
                    .font(theme.ui(kit))
                    .color(theme.warn),
                )
                .child(
                    row()
                        .key("btn-source-load-anyway")
                        .px(8.0)
                        .py(4.0)
                        .radius(5.0)
                        .fill(theme.accent)
                        .cursor(Cursor::Pointer)
                        .on_press(move |st: &mut AppState| {
                            st.load_whole(&path_owned, MainViewMode::Source)
                        })
                        .child(
                            text("Load anyway")
                                .font(theme.small(kit))
                                .color(theme.on_accent),
                        ),
                ),
        );
    } else if !lines.is_empty() {
        s.main_list_mounted();
        let look = Rc::new(RowLook::new(theme, kit, syn));
        let keys = lines.clone();
        content = content.child(
            col()
                .key(SOURCE_ROWS_KEY)
                .w_full()
                .growth(rows_land_at_once())
                .virtual_rows(
                    lines.len(),
                    // The pane's padding and the row's, the line number and the gap, and the
                    // blame column when it shows.
                    code_row_height(
                        s,
                        theme,
                        (
                            46.0 + if s.blame.shown {
                                blame_column_width(s, theme)
                            } else {
                                0.0
                            },
                            5.0,
                            0.0,
                        ),
                        1.0,
                    ),
                    move |st: &AppState, index| {
                        if index < keys.len() {
                            Cow::Owned(st.source_line_key(index as u32 + 1))
                        } else {
                            Cow::Borrowed("")
                        }
                    },
                    move |st: &AppState, index| source_row_el(st, &lines, index, &look),
                )
                .virtual_rows_version(lines_version)
                .on_visible_rows(main_rows_in_view)
                .selection_group(true)
                .selection_copy(|selection| {
                    crate::copy_ui::code_copy(selection, false, None, |_, _| None)
                        .map(|copy| copy.text)
                }),
        );
    }

    let mut pane = col()
        .key(MAIN_PANE_KEY)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(theme.bg)
        .child(wrap_when_enlarged(header, theme))
        .child(if s.preview.active {
            crate::preview::render_body(s, theme, kit, syn)
        } else {
            kit.scroll_bar(crate::preview::track_text_scroll(
                col()
                    .key("source-scroll")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(content),
                s,
            ))
        });
    if let Some(strip) = blame_strip_el(s, theme, kit) {
        pane = pane.child(strip);
    }
    pane_region(pane, FocusPane::Diff, "Source", s, theme)
}

/// What the rows of a list are drawn with. Rune builds a row when it lays the list out,
/// after the view has returned, so the rows keep their own copy.
struct RowLook {
    theme: GuiTheme,
    kit: Kit,
    syn: SyntaxTheme,
}

impl RowLook {
    fn new(theme: &GuiTheme, kit: &Kit, syn: &SyntaxTheme) -> Self {
        Self {
            theme: theme.clone(),
            kit: kit.clone(),
            syn: *syn,
        }
    }
}

/// How the long lists size their rows: at once. A growth stack eases a row to a new height
/// by default (it was made for rows that stream in); here a row has its height in the frame
/// it is laid out.
pub(crate) fn rows_land_at_once() -> GrowthSpec {
    GrowthSpec {
        spring: Spring::NONE,
        ..GrowthSpec::default()
    }
}

/// The column in a main pane's scroll view: the rows of its list, or what stands in for
/// them.
fn main_content(key: &'static str, gap: f32) -> El {
    col().key(key).w_full().padding(10.0).gap(gap)
}

/// Space between the blocks of the diff pane (file comments, gap rows, hunk cards).
const DIFF_BLOCK_GAP: f32 = 6.0;
/// Corner radius of a hunk's card.
const HUNK_CARD_RADIUS: f32 = 6.0;

/// What a monospace character is taken to be wide, as a part of the font size. Only the
/// height rows are taken to have before they are laid out depends on it.
const MONO_ADVANCE: f32 = 0.6;

/// The height a row of code is taken to have until it has been laid out, measured and
/// placed: the average over the rows of the file, from how long its lines are and how many
/// characters fit the pane before a line wraps. `gutter` is what a row spends on padding,
/// line numbers and sign, as `(points, small characters, code characters)`, and `sides` is
/// how many columns of code share the pane.
///
/// Before the pane has been laid out its width is not known, and a row is one line.
fn code_row_height(s: &AppState, theme: &GuiTheme, gutter: (f32, f32, f32), sides: f32) -> f32 {
    let fonts = &theme.fonts;
    let pane = s.preview.text_viewport_width();
    let lines = if pane > 0.0 {
        let code_char = MONO_ADVANCE * fonts.mono.size + fonts.code_letter_spacing;
        let small_char = MONO_ADVANCE * fonts.mono_small.size + fonts.code_letter_spacing;
        let text = pane / sides - gutter.0 - gutter.1 * small_char - gutter.2 * code_char;
        let columns = (text / code_char.max(1.0)).floor().max(8.0) as usize;
        s.average_lines_per_row(columns)
    } else {
        1.0
    };
    lines * fonts.mono.line_height + 2.0
}

/// The rows of the diff in the pane, built by index for the part in view. `None` for a diff
/// without rows.
fn diff_rows_list(s: &AppState, theme: &GuiTheme, kit: &Kit, syn: &SyntaxTheme) -> Option<El> {
    let (rows, version) = s.diff_rows_versioned();
    if rows.is_empty() {
        return None;
    }
    s.main_list_mounted();
    let look = Rc::new(RowLook::new(theme, kit, syn));
    let keys = rows.clone();
    // Unified: the pane's padding and the row's, both line numbers, the sign and two gaps.
    // Split: half the pane each, less the cell's padding, one line number, sign and gaps.
    let estimate = match rows.layout() {
        DiffLayoutMode::Unified => code_row_height(s, theme, (52.0, 9.0, 1.0), 1.0),
        DiffLayoutMode::SideBySide => code_row_height(s, theme, (35.0, 4.0, 1.0), 2.0),
    };
    let split = rows.layout() == DiffLayoutMode::SideBySide;
    let side = split.then_some(s.code_selection_side).flatten();
    Some(
        col()
            .key(DIFF_ROWS_KEY)
            .w_full()
            .growth(rows_land_at_once())
            .virtual_rows(
                rows.len(),
                estimate,
                move |st: &AppState, index| match &st.focused {
                    Some(focused) => Cow::Owned(st.main_row_key(&keys.key(index, focused))),
                    None => Cow::Borrowed(""),
                },
                move |st: &AppState, index| diff_row_el(st, &rows, index, &look),
            )
            .virtual_rows_version(version)
            .on_visible_rows(main_rows_in_view)
            // The code of the rows is one selection, also past the rows in view.
            .selection_group(true)
            .selection_copy(move |selection| {
                crate::copy_ui::code_copy(selection, split, side, |_, _| None).map(|copy| copy.text)
            })
            .on_selection_change(|st: &mut AppState, change, tx: &mut Tx| {
                // Only a new side changes what is drawn: a drag does not rebuild the view.
                if !st.code_selection_changed(change) {
                    tx.live_only();
                }
            }),
    )
}

/// The list of the main pane reports which of its rows are in view: a page of the cursor is
/// that many rows.
fn main_rows_in_view(st: &mut AppState, in_view: std::ops::Range<usize>) -> bool {
    st.set_main_rows_in_view(in_view);
    // Nothing the view draws depends on it.
    false
}

/// How the cursor marks a line of the main pane.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CursorMark {
    /// The cursor is on another row.
    Off,
    /// The cursor's row, in the half of a Split row the cursor is not in.
    Row,
    /// The line the cursor is on.
    Line,
}

impl CursorMark {
    /// The mark of a cell on `side` when the cursor is on `cursor_side` of its row (`None`:
    /// the cursor is on another row).
    fn of_cell(cursor_side: Option<DiffSide>, side: DiffSide) -> Self {
        match cursor_side {
            None => Self::Off,
            Some(at) if at == side => Self::Line,
            Some(_) => Self::Row,
        }
    }

    /// Draws the mark on `cell`, which is the whole row or one half of a Split row: a line
    /// above and below in the theme's focus colour, so the row stands out on every
    /// background a line can have, and a bar at the left of the line itself. Dimmed while
    /// another pane has the keyboard.
    fn draw(self, cell: El, s: &AppState, theme: &GuiTheme) -> El {
        let bar = match self {
            Self::Off => return cell,
            Self::Row => 0.0,
            Self::Line => CURSOR_BAR_WIDTH,
        };
        let color = if s.focused_pane() == FocusPane::Diff {
            theme.border_focus
        } else {
            theme.border_focus.alpha(0.5)
        };
        cell.border_sides([1.0, 0.0, 1.0, bar], color)
    }

    /// The background of a line that has `plain` when the cursor is elsewhere: the cursor
    /// tints a line that has no colour of its own, and leaves an added or deleted line and
    /// the line a jump went to the colour that says what they are.
    fn fill(self, plain: Color, tinted: bool, theme: &GuiTheme) -> Color {
        if self == Self::Off || tinted {
            plain
        } else {
            theme.cursor_bg
        }
    }
}

/// Width of the bar at the left of the cursor line.
const CURSOR_BAR_WIDTH: f32 = 3.0;

/// Row `index` of the diff. A hunk's card has no element of its own: each of its rows draws
/// its part of the card's border, and the space above a block belongs to the row that
/// starts it, so a row can be placed without the rows around it being built.
fn diff_row_el(s: &AppState, rows: &DiffRows, index: usize, look: &RowLook) -> El {
    let (Some(focused), Some(row)) = (&s.focused, rows.get(index)) else {
        return el();
    };
    s.main_rows_drawn();
    let (theme, kit) = (&look.theme, &look.kit);
    let stamp = s.main_rows_stamp();
    let body = match row {
        DiffRow::FileComment { .. } | DiffRow::LineComment { .. } => {
            match comment_of_row(row, focused) {
                Some(comment) => {
                    render_inline_comment_card(s, comment, theme, kit, &look.syn, CardPlace::Diff)
                }
                None => return el(),
            }
        }
        DiffRow::FileThread { .. } | DiffRow::LineThread { .. } => {
            let Some(placed) = rows.thread_of_row(row) else {
                return el();
            };
            let Some(thread) = s.pr_threads().get(placed.index) else {
                return el();
            };
            let shown = glintdiff_core::review_threads::ShownThread {
                thread,
                copy_of: placed.copy_of,
            };
            crate::github_ui::render_thread_card(
                s,
                shown,
                Some(placed.place),
                theme,
                kit,
                &look.syn,
                CardPlace::Diff,
            )
        }
        DiffRow::Gap { gap } => {
            let hidden = match focused.diff.hunks.get(gap) {
                Some(hunk) => hunk.hidden_before,
                None => focused.diff.hidden_after,
            };
            render_expand_gap_row(gap, hidden, stamp, theme, kit)
        }
        DiffRow::HunkHeader { hunk } => {
            let Some(header) = focused.diff.hunks.get(hunk).map(|h| h.header.as_str()) else {
                return el();
            };
            let status = focused
                .hunk_statuses
                .get(hunk)
                .copied()
                .unwrap_or(DerivedStatus::Unreviewed);
            render_hunk_header(hunk, header, status, stamp, theme, kit)
        }
        DiffRow::Line { hunk, line } => {
            let Some(hunk) = focused.diff.hunks.get(hunk) else {
                return el();
            };
            let active_highlight = s
                .highlighted_line
                .as_ref()
                .filter(|(path, _, _)| path == &focused.stat.path)
                .map(|(_, line, side)| (*line, *side));
            // The side the cursor is on, when this is its row.
            let cursor_side = s
                .cursor_line()
                .filter(|&(side, line)| rows.row_of_line(side, line) == Some(index))
                .map(|(side, _)| side);
            match rows.layout() {
                DiffLayoutMode::Unified => match hunk.lines.get(line) {
                    Some(line) => {
                        render_unified_line_row(s, line, active_highlight, cursor_side, stamp, look)
                    }
                    None => return el(),
                },
                DiffLayoutMode::SideBySide => match hunk.side_by_side.get(line) {
                    Some(pair) => render_split_line_row(
                        s,
                        pair.left.as_ref(),
                        pair.right.as_ref(),
                        active_highlight,
                        cursor_side,
                        stamp,
                        look,
                    ),
                    None => return el(),
                },
            }
        }
    };
    let body = if row.in_card() {
        hunk_card_slice(
            body,
            matches!(row, DiffRow::HunkHeader { .. }),
            rows.ends_card(index),
            theme,
        )
    } else {
        body
    };
    let is_comment = row.is_card();
    let row_el = col()
        .w_full()
        .pt(if row.starts_block() && index > 0 {
            DIFF_BLOCK_GAP
        } else {
            0.0
        })
        .child(body);
    // The pane holds the reader by the first line of code in view, never by a comment card:
    // a card that folds or opens (by hand, or because its state changed) changes its own
    // height, and the code under it must stay where the reader has it.
    if is_comment {
        row_el.no_scroll_anchor()
    } else {
        row_el
    }
}

/// One row's part of a hunk's card: the side borders, and on the first and last row the top
/// and bottom edge with their rounded corners. Rows drawn under one another make the card.
fn hunk_card_slice(body: El, first: bool, last: bool, theme: &GuiTheme) -> El {
    let radius = |on: bool| if on { HUNK_CARD_RADIUS } else { 0.0 };
    let width = |on: bool| if on { 1.0 } else { 0.0 };
    let corners = [radius(first), radius(first), radius(last), radius(last)];
    col()
        .w_full()
        .corners(corners)
        .clip_corners(corners)
        .border_sides([width(first), 1.0, width(last), 1.0], theme.border_subtle)
        .child(body)
}

/// The strip under the Source view naming the cursor line's commit, with its issue and pull
/// request references linked. `None` when the gutter is off or the line's blame is not read.
fn blame_strip_el(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    if s.view() != WorkspaceView::Repo || !s.blame.shown {
        return None;
    }
    let text_value = s.blame_strip()?;
    Some(
        row()
            .key("blame-strip")
            .w_full()
            .px(12.0)
            .py(4.0)
            .fill(theme.panel)
            .border_sides([1.0, 0.0, 0.0, 0.0], theme.border_subtle)
            .child(
                crate::links_ui::linked_text(s, &text_value, theme)
                    .truncate()
                    .font(theme.mono_small(kit)),
            ),
    )
}

/// Row `index` of the Source view: line `index + 1` of the file.
fn source_row_el(s: &AppState, lines: &SourceLines, index: usize, look: &RowLook) -> El {
    let Some(sv) = &s.source_view else {
        return el();
    };
    let Some(line_text) = lines.line(&sv.blob.text, index) else {
        return el();
    };
    s.main_rows_drawn();
    let (theme, kit, syn) = (&look.theme, &look.kit, &look.syn);
    let stamp = s.main_rows_stamp();
    let ln = index + 1;
    let line_no = ln as u32;
    // The line a jump landed on (a symbol of the AST Symbols tab, `Ctrl-o`).
    // The Source view is the new version: a line marked on the old side is not one of its.
    // The line of the match in-file find is on, and the lines it found: the bar names the
    // one, the pane marks them.
    // The matches are in document order: the row asks for its line by binary search, not by
    // walking the whole list.
    let find_match = s.find.as_ref().and_then(|find| {
        find.matches_on_line(line_no).first().map(|found| {
            find.current_match()
                .is_some_and(|current| current.line == found.line && current.column == found.column)
        })
    });
    let is_highlighted = s
        .highlighted_line
        .as_ref()
        .is_some_and(|(path, line, side)| {
            path == &sv.path && *side == DiffSide::New && *line == line_no
        })
        || find_match == Some(true);
    let hl = s
        .source_highlights
        .get(index)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut line_row = row()
        .key(source_line_element_key(line_no))
        .w_full()
        .px(8.0)
        .py(1.0)
        .gap(10.0)
        // A press on a line makes it the reading position, as in the diff.
        .on_background_press(move |st: &mut AppState| {
            if st.main_rows_are(stamp) {
                st.active_diff_cursor = Some((DiffSide::New, line_no, None));
            }
        });
    let cursor = if s.cursor_line().map(|(_, line)| line) == Some(line_no) {
        CursorMark::Line
    } else {
        CursorMark::Off
    };
    if is_highlighted {
        line_row = line_row
            .fill(theme.accent.alpha(0.18))
            .border_sides([0.0, 0.0, 0.0, 2.0], theme.accent);
    } else if find_match == Some(false) {
        line_row = line_row.fill(theme.accent.alpha(0.08));
    } else if cursor != CursorMark::Off {
        line_row = line_row.fill(theme.cursor_bg);
    }
    let line_row = cursor.draw(line_row, s, theme);
    let blame = blame_cell(s, line_no, theme, kit, stamp);
    let marker = (s.view() == WorkspaceView::Repo).then(|| {
        let mark = s
            .source_gutter
            .as_ref()
            .and_then(|gutter| gutter.at(line_no))
            .copied()
            .unwrap_or_default();
        let mark_color = match mark.change {
            SourceGutterChange::Added => theme.good,
            SourceGutterChange::Modified => theme.warn,
            SourceGutterChange::Unchanged if mark.deleted_before || mark.deleted_after => {
                theme.crit
            }
            SourceGutterChange::Unchanged => theme.muted,
        };
        let marker_text = if mark.comments > 0 {
            format!("{}●", mark.bar())
        } else {
            mark.bar().to_string()
        };
        // The cell is there on every line, so a mark never shifts its line number or code to
        // the right. Only a mark of this line takes a press.
        let cell = text(marker_text)
            .font(theme.mono_small(kit))
            .color(if mark.comments > 0 {
                theme.info
            } else {
                mark_color
            })
            .w(12.0);
        if mark.is_marked() {
            cell.cursor(Cursor::Pointer)
                .help(if mark.comments > 0 {
                    "Open this line in Review View (it has comments)"
                } else {
                    "Open this line in Review View"
                })
                .on_press(move |st: &mut AppState| {
                    if st.main_rows_are(stamp) {
                        st.jump_to_review_at(line_no, None);
                    }
                })
        } else {
            cell
        }
    });
    let code_line = crate::copy_ui::CodeLine {
        side: DiffSide::New,
        line: line_no,
        rows_stamp: stamp,
    };
    // The row is the list's, under the list's key for it; the line keeps its own key inside.
    let mut row = line_row;
    if let Some(blame) = blame {
        row = row.child(blame);
    }
    if let Some(marker) = marker {
        row = row.child(marker);
    }
    col().w_full().child(
        row.child(
            text(format!("{ln:>5}"))
                .key(source_line_number_key(line_no))
                .font(theme.mono_small(kit))
                .color(if is_highlighted {
                    theme.accent
                } else {
                    theme.muted
                }),
        )
        .child(
            col().grow(1.0).min_w(0.0).child(
                diff_code_el_interactive(
                    line_text,
                    hl,
                    &[],
                    source_line_identifiers(s, &sv.path, line_no),
                    DiffSide::New,
                    Some(line_no),
                    false,
                    s.nav_modifier_held,
                    stamp,
                    theme,
                    syn,
                    theme.ink,
                    theme.bg,
                    theme.mono(kit),
                )
                .selection_color(kit.selection())
                .on_secondary_press(move |s: &mut AppState, at, tx| {
                    crate::copy_ui::code_menu(s, Some(code_line), at, tx);
                }),
            ),
        ),
    )
}

/// How many characters of a commit's details the gutter beside a pane of `pane` pixels shows.
/// A narrow pane shows the age bar alone; the strip under it still names the commit.
fn blame_meta_chars(pane: f32) -> usize {
    if pane >= 900.0 {
        28
    } else if pane >= 620.0 {
        18
    } else {
        0
    }
}

/// [`blame_meta_chars`] for the pane as it was laid out. Before the scroll area has reported
/// its width, a row is taken to show the age bar alone, as `code_row_height` takes it to be one
/// line.
fn blame_meta_chars_for(s: &AppState) -> usize {
    blame_meta_chars(s.preview.text_viewport_width())
}

/// The width in pixels of the blame column, for the wrap estimate of the source rows.
fn blame_column_width(s: &AppState, theme: &GuiTheme) -> f32 {
    let chars = blame_meta_chars_for(s);
    if chars == 0 {
        return 0.0;
    }
    let char_width = MONO_ADVANCE * theme.fonts.mono_small.size + theme.fonts.code_letter_spacing;
    // The bar, a gap, the details and the row's gap.
    char_width * (chars as f32 + 1.0) + 16.0
}

/// The blame cells at the start of a source line: the age bar and, where a run of one commit
/// begins, its short id, author and age. Every line reserves the same width, so the code does
/// not move as the reader scrolls. A press opens the commit.
fn blame_cell(s: &AppState, line: u32, theme: &GuiTheme, kit: &Kit, stamp: u64) -> Option<El> {
    if s.view() != WorkspaceView::Repo || !s.blame.shown {
        return None;
    }
    let chars = blame_meta_chars_for(s);
    let char_width = MONO_ADVANCE * theme.fonts.mono_small.size + theme.fonts.code_letter_spacing;
    // While the lines are on their way the same column stays blank, with the same bar, gap
    // and details width, so the code does not move when they arrive.
    let blank = |chars: usize| {
        let small = theme.mono_small(kit);
        if chars == 0 {
            return row()
                .key(format!("blame-cell-{line}"))
                .child(text(" ").font(small).w(char_width));
        }
        row()
            .key(format!("blame-cell-{line}"))
            .gap(6.0)
            .center_y()
            .child(text(" ").font(small).w(char_width))
            .child(text(" ").font(small).w(char_width * chars as f32 + 2.0))
    };
    let Some(file) = s.blame.file.as_ref() else {
        return Some(blank(chars));
    };
    let Some(blamed) = file.at(line) else {
        return Some(blank(chars));
    };
    let color = theme.blame_color(blamed.age(), blamed.uncommitted);
    let small = theme.mono_small(kit);
    let bar = text("▌").font(small).color(color).w(char_width);
    let oid = blamed
        .commit
        .as_ref()
        .map(|commit| commit.oid.clone())
        .filter(|_| !blamed.uncommitted);
    let mut cell = row()
        .key(format!("blame-cell-{line}"))
        .gap(6.0)
        .center_y()
        .child(bar);
    if chars > 0 {
        let text_value = if file.starts_run(line) {
            match &blamed.commit {
                Some(commit) if chars >= 22 => format!(
                    "{} {} · {}",
                    commit.short_oid,
                    commit.author_name,
                    file.short_age_text(commit.authored_at)
                ),
                Some(commit) => format!(
                    "{} · {}",
                    commit.short_oid,
                    file.short_age_text(commit.authored_at)
                ),
                None => "Not committed yet".to_string(),
            }
        } else {
            String::new()
        };
        let char_width =
            MONO_ADVANCE * theme.fonts.mono_small.size + theme.fonts.code_letter_spacing;
        let meta = text(cut_to(&text_value, chars))
            .font(small)
            .color(theme.muted)
            .w(char_width * chars as f32 + 2.0);
        cell = cell.child(meta);
        if let Some(oid) = oid {
            let press_oid = oid.clone();
            cell = cell
                .cursor(Cursor::Pointer)
                .help("Open the commit that last changed this line (gb)")
                .on_press(move |st: &mut AppState| {
                    if st.main_rows_are(stamp) {
                        st.blame_open_commit_for(&press_oid);
                    }
                });
        }
    } else if let Some(oid) = oid {
        // The bar alone is the gutter when the pane has no room for details: it is the
        // pressable way to the commit all the same.
        cell = cell
            .cursor(Cursor::Pointer)
            .help("Open the commit that last changed this line (gb)")
            .on_press(move |st: &mut AppState| {
                if st.main_rows_are(stamp) {
                    st.blame_open_commit_for(&oid);
                }
            });
    }
    Some(cell)
}

/// `text` cut to `width` characters.
fn cut_to(text: &str, width: usize) -> String {
    text.chars().take(width).collect()
}

fn render_expand_gap_row(
    gap_index: usize,
    hidden: usize,
    stamp: u64,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    row()
        .key(format!("expand-gap-{gap_index}"))
        .w_full()
        .px(10.0)
        .py(4.0)
        .radius(4.0)
        .fill(theme.panel)
        .on_press(move |st: &mut AppState| {
            if st.main_rows_are(stamp) {
                st.expand_gap(gap_index);
            }
        })
        .child(
            text(format!("↕ {hidden} hidden lines — click to expand +20"))
                .font(theme.mono_small(kit))
                .color(theme.muted),
        )
}

fn render_hunk_header(
    hunk_index: usize,
    header: &str,
    status: DerivedStatus,
    stamp: u64,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let st_color = derived_status_color(status, theme);
    row()
        .key(format!("hunk-hdr-{hunk_index}"))
        .w_full()
        .px(10.0)
        .py(5.0)
        .gap(8.0)
        .center_y()
        .fill(theme.hunk_bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(
            text(format!(
                "[{}] Hunk #{}  {header}",
                status.badge(),
                hunk_index + 1
            ))
            .font(theme.mono_small(kit))
            .color(st_color),
        )
        .child(el().grow(1.0))
        .child(
            row()
                .key(format!("hunk-comment-{hunk_index}"))
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .fill(theme.panel)
                .on_press(move |st: &mut AppState, tx: &mut Tx| {
                    if st.main_rows_are(stamp) {
                        st.open_composer(None, Some(hunk_index));
                        tx.focus_when_shown(COMPOSER_INPUT_KEY, false);
                    }
                })
                .child(
                    text("Note")
                        .font(theme.small(kit))
                        .color(theme.ink_secondary),
                ),
        )
        .child(
            row()
                .key(format!("hunk-toggle-{hunk_index}"))
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .fill(if status == DerivedStatus::Reviewed {
                    theme.good.alpha(0.25)
                } else {
                    theme.panel
                })
                .on_press(move |st: &mut AppState| {
                    if st.main_rows_are(stamp) {
                        st.toggle_hunk_reviewed(hunk_index);
                    }
                })
                .child(
                    text(if status == DerivedStatus::Reviewed {
                        "✓ Reviewed"
                    } else {
                        "Mark Hunk"
                    })
                    .font(theme.small(kit))
                    .color(st_color),
                ),
        )
}

/// The highlights or identifiers of line `line` (1-based) in a per-line table.
/// The identifiers a `⌘`/`Ctrl`+click can go to on line `line` of the Source view of `path`.
/// Go to definition reads the new side of the focused diff, so only the Source view of the
/// selected changed file, whose lines are that side's, has any.
fn source_line_identifiers<'a>(
    s: &'a AppState,
    path: &str,
    line: u32,
) -> &'a [glintdiff_core::ast::LineIdentifier] {
    if s.view() == WorkspaceView::Repo {
        if s.source_view.as_ref().map(|view| view.path.as_str()) == Some(path) {
            return of_line(&s.source_identifiers, Some(line));
        }
        return &[];
    }
    let of_this_file = s.focused.as_ref().is_some_and(|f| f.stat.path == path)
        && s.selected_path.as_deref() == Some(path);
    if !of_this_file {
        return &[];
    }
    of_line(&s.new_identifiers, Some(line))
}

fn of_line<T>(per_line: &[Vec<T>], line: Option<u32>) -> &[T] {
    line.and_then(|n| per_line.get(n.saturating_sub(1) as usize))
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn render_unified_line_row(
    s: &AppState,
    line: &DiffLine,
    active_highlight: Option<(u32, DiffSide)>,
    cursor_side: Option<DiffSide>,
    stamp: u64,
    look: &RowLook,
) -> El {
    let (theme, kit, syn) = (&look.theme, &look.kit, &look.syn);
    let (side, ln) = unified_line_anchor(line);
    // A row of the Unified layout is one line: the cursor is on it or it is not.
    let cursor = if cursor_side.is_some() {
        CursorMark::Line
    } else {
        CursorMark::Off
    };
    let (sign, bg, emph_bg, sign_color) = match line.kind {
        DiffLineKind::Context => (" ", theme.bg, theme.bg, theme.muted),
        DiffLineKind::Added => ("+", theme.add_bg, theme.add_emph_bg, theme.add_sign),
        DiffLineKind::Deleted => ("-", theme.del_bg, theme.del_emph_bg, theme.del_sign),
    };
    // A context or added line is a line of the new file, a deleted one of the old file.
    let (hl, ids) = match side {
        DiffSide::New => (
            of_line(&s.new_highlights, line.new_line),
            of_line(&s.new_identifiers, line.new_line),
        ),
        DiffSide::Old => (
            of_line(&s.old_highlights, line.old_line),
            of_line(&s.old_identifiers, line.old_line),
        ),
    };
    let code_line = ln.map(|line_no| crate::copy_ui::CodeLine {
        side,
        line: line_no,
        rows_stamp: stamp,
    });

    let is_highlighted = active_highlight.is_some_and(|(h_ln, h_side)| match h_side {
        DiffSide::New => line.new_line == Some(h_ln),
        DiffSide::Old => line.old_line == Some(h_ln),
    });

    let old_no = line
        .old_line
        .map(|n| format!("{n:>4}"))
        .unwrap_or_else(|| "    ".into());
    let new_no = line
        .new_line
        .map(|n| format!("{n:>4}"))
        .unwrap_or_else(|| "    ".into());

    let mut r = row()
        .w_full()
        .px(8.0)
        .py(1.0)
        .gap(8.0)
        .fill(if is_highlighted {
            theme.accent.alpha(0.18)
        } else {
            cursor.fill(bg, line.kind != DiffLineKind::Context, theme)
        });
    if is_highlighted {
        r = r.border_sides([0.0, 0.0, 0.0, 2.0], theme.accent);
    }
    r = cursor.draw(r, s, theme);
    if let Some(n) = ln {
        r = r
            .key(diff_line_element_key(DiffLayoutMode::Unified, side, n))
            .on_background_press(move |st: &mut AppState| {
                if st.main_rows_are(stamp) {
                    st.active_diff_cursor = Some((side, n, None));
                }
            });
    }

    r.child(
        text(format!("{old_no} {new_no}"))
            .font(theme.mono_small(kit))
            .color(if is_highlighted {
                theme.accent
            } else {
                theme.muted
            }),
    )
    .child(text(sign).font(theme.mono(kit)).color(sign_color))
    .child(
        col().grow(1.0).min_w(0.0).child(
            diff_code_el_interactive(
                &line.content,
                hl,
                &line.inline_spans,
                ids,
                side,
                ln,
                line.kind != DiffLineKind::Context,
                s.nav_modifier_held,
                stamp,
                theme,
                syn,
                theme.ink,
                emph_bg,
                theme.mono(kit),
            )
            .selection_color(kit.selection())
            .on_secondary_press(move |s: &mut AppState, at, tx| {
                crate::copy_ui::code_menu(s, code_line, at, tx);
            }),
        ),
    )
}

fn render_split_line_row(
    s: &AppState,
    left: Option<&DiffLine>,
    right: Option<&DiffLine>,
    active_highlight: Option<(u32, DiffSide)>,
    cursor_side: Option<DiffSide>,
    stamp: u64,
    look: &RowLook,
) -> El {
    row()
        .w_full()
        .child(render_split_cell(
            s,
            left,
            DiffSide::Old,
            active_highlight,
            CursorMark::of_cell(cursor_side, DiffSide::Old),
            stamp,
            look,
        ))
        .child(
            el().w(1.0)
                .fill(look.theme.border_subtle)
                // Every press, wherever it goes down: left of this line is the old side. A
                // selection a press drags out in the rows started on that side.
                .on_any_press(|st: &mut AppState, _, p: PointerEvent, _: &mut Tx| {
                    st.press_side = Some(if p.x < 0.0 {
                        DiffSide::Old
                    } else {
                        DiffSide::New
                    });
                }),
        )
        .child(render_split_cell(
            s,
            right,
            DiffSide::New,
            active_highlight,
            CursorMark::of_cell(cursor_side, DiffSide::New),
            stamp,
            look,
        ))
}

fn render_split_cell(
    s: &AppState,
    cell: Option<&DiffLine>,
    side: DiffSide,
    active_highlight: Option<(u32, DiffSide)>,
    cursor: CursorMark,
    stamp: u64,
    look: &RowLook,
) -> El {
    let (theme, kit, syn) = (&look.theme, &look.kit, &look.syn);
    let Some(line) = cell else {
        let empty = row()
            .grow(1.0)
            .min_w(0.0)
            .px(6.0)
            .py(1.0)
            .fill(theme.panel.alpha(0.6));
        return cursor.draw(empty, s, theme);
    };

    let (sign, bg, emph_bg, sign_color) = match line.kind {
        DiffLineKind::Context => (" ", theme.bg, theme.bg, theme.muted),
        DiffLineKind::Added => ("+", theme.add_bg, theme.add_emph_bg, theme.add_sign),
        DiffLineKind::Deleted => ("-", theme.del_bg, theme.del_emph_bg, theme.del_sign),
    };
    // The left cell is the old file, the right cell the new one.
    let (ln, hl, ids) = match side {
        DiffSide::Old => (
            line.old_line,
            of_line(&s.old_highlights, line.old_line),
            of_line(&s.old_identifiers, line.old_line),
        ),
        DiffSide::New => (
            line.new_line,
            of_line(&s.new_highlights, line.new_line),
            of_line(&s.new_identifiers, line.new_line),
        ),
    };
    let code_line = ln.map(|line_no| crate::copy_ui::CodeLine {
        side,
        line: line_no,
        rows_stamp: stamp,
    });
    let is_highlighted =
        active_highlight.is_some_and(|(h_ln, h_side)| h_side == side && ln == Some(h_ln));
    let no_str = ln
        .map(|n| format!("{n:>4}"))
        .unwrap_or_else(|| "    ".into());

    let mut r = row()
        .grow(1.0)
        .min_w(0.0)
        .clip_rounded(0.0)
        .px(6.0)
        .py(1.0)
        .gap(6.0)
        .fill(if is_highlighted {
            theme.accent.alpha(0.18)
        } else {
            cursor.fill(bg, line.kind != DiffLineKind::Context, theme)
        });
    if is_highlighted {
        r = r.border_sides([0.0, 0.0, 0.0, 2.0], theme.accent);
    }
    r = cursor.draw(r, s, theme);
    if let Some(n) = ln {
        r = r
            .key(diff_line_element_key(DiffLayoutMode::SideBySide, side, n))
            .on_background_press(move |st: &mut AppState| {
                if st.main_rows_are(stamp) {
                    st.active_diff_cursor = Some((side, n, None));
                }
            });
    }

    r.child(
        text(no_str)
            .font(theme.mono_small(kit))
            .color(if is_highlighted {
                theme.accent
            } else {
                theme.muted
            }),
    )
    .child(text(sign).font(theme.mono(kit)).color(sign_color))
    .child(
        col()
            .grow(1.0)
            .min_w(0.0)
            .clip_rounded(0.0)
            .child(other_side_unmarked(
                diff_code_el_interactive(
                    &line.content,
                    hl,
                    &line.inline_spans,
                    ids,
                    side,
                    ln,
                    line.kind != DiffLineKind::Context,
                    s.nav_modifier_held,
                    stamp,
                    theme,
                    syn,
                    theme.ink,
                    emph_bg,
                    theme.mono(kit),
                )
                .selection_color(kit.selection())
                .on_secondary_press(move |s: &mut AppState, at, tx| {
                    crate::copy_ui::code_menu(s, code_line, at, tx);
                }),
                s.code_selection_side.is_some_and(|on| on != side),
            )),
    )
}

/// The code of a Split cell while a selection runs on the other side: still selectable, so a
/// press on it starts a new selection, but the selection is not drawn on it, because a copy
/// takes only the lines of the side the selection started on (`copy_ui`).
fn other_side_unmarked(code: El, unmarked: bool) -> El {
    if unmarked {
        code.selection_color(Color::TRANSPARENT)
    } else {
        code
    }
}

/// A comment as a card: its tag, state and the button that resolves or reopens it, its body as
/// Markdown, and each reply under the name of who wrote it. Bodies are drawn from what was
/// prepared when the comments were loaded (`description_ui`), never parsed here.
/// The chevron at the start of a card's heading in the diff that folds the card to its heading
/// or opens it, whatever the comment's state.
fn fold_button(cid: i64, folded: bool, theme: &GuiTheme, kit: &Kit) -> El {
    let (arrow, help) = if folded {
        ("▸", "Open the comment (z)")
    } else {
        ("▾", "Fold the comment (z)")
    };
    row()
        .key(format!("fold-btn-{cid}"))
        .role("button")
        .label(help)
        .help(help)
        .px(4.0)
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| {
            // A card in the diff belongs to the file in the pane: while another version of it
            // is on its way, the answer would show the fold as it was.
            if st.acts_on_shown_file() {
                st.toggle_comment_fold(cid);
            }
        })
        .child(text(arrow).font(theme.ui_semibold(kit)).color(theme.muted))
}

/// The line a folded card shows under its heading: when it was written, how many replies it
/// has (and whether one came after its state last changed) and the first line of its text,
/// cut to the card.
fn folded_line(s: &AppState, c: &ReviewComment, theme: &GuiTheme, kit: &Kit) -> El {
    let cid = c.id;
    let mut parts = vec![s.clock.card_line(c.created_at, c.edited_at)];
    parts.extend(comment_fold::replies_count(c));
    let new_reply = comment_fold::has_new_reply(c);
    let first = comment_fold::first_line(&c.body);
    row()
        .key(format!("comment-folded-{cid}"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
            text(parts.join(" · "))
                .key(format!("comment-times-{cid}"))
                .help(s.clock.card_tooltip(c.created_at, c.edited_at))
                .font(theme.small(kit))
                .color(theme.muted),
        )
        .children(new_reply.then(|| {
            text(format!("· {}", comment_fold::NEW_REPLY))
                .key(format!("comment-new-reply-{cid}"))
                .font(theme.small(kit))
                .color(theme.warn)
        }))
        .children((!first.is_empty()).then(|| {
            text(format!("— {first}"))
                .key(format!("comment-first-line-{cid}"))
                .truncate()
                .min_w(0.0)
                .grow(1.0)
                .font(theme.small(kit))
                .color(theme.ink_secondary)
        }))
}

/// Where a comment card is drawn: in the diff, where it folds, or in the Comments tab, where
/// it is always whole.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardPlace {
    Diff,
    CommentsTab,
}

/// What a comment published to GitHub has where its Edit button would be: "published to
/// GitHub", a link to it there when there is one, and `Reply`, which replies in its thread on
/// GitHub (said to need a sync while that thread has not been read).
fn published_controls(s: &AppState, c: &ReviewComment, theme: &GuiTheme, kit: &Kit) -> El {
    let cid = c.id;
    let thread = s.published_thread(cid);
    let link = glintdiff_core::review_threads::published_link(c, thread);
    // A link as every link to GitHub is drawn: it opens the page in the browser.
    let label = match link {
        Some(url) => crate::links_ui::link_label("published to GitHub", Some(&url), theme)
            .help("Open it on GitHub. Published comments are edited there, not here."),
        None => text("published to GitHub")
            .color(theme.info)
            .help("Published comments are edited on GitHub, not here."),
    }
    .key(format!("comment-locked-{cid}"))
    .font(theme.small(kit));
    row().gap(8.0).center_y().child(label).child(
        row()
            .key(format!("published-reply-btn-{cid}"))
            .role("button")
            .label("Reply on GitHub")
            .help("Reply in its thread on GitHub")
            .px(6.0)
            .py(2.0)
            .radius(4.0)
            .fill(theme.panel)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut AppState, tx: &mut Tx| {
                st.reply_to_published(cid);
                if st.thread_dialog.is_some() {
                    tx.focus_when_shown(crate::thread_actions_ui::THREAD_REPLY_INPUT_KEY, false);
                    st.pending_focus = None;
                }
            })
            .child(text("Reply").font(theme.small(kit)).color(theme.muted)),
    )
}

pub(crate) fn render_inline_comment_card(
    s: &AppState,
    c: &ReviewComment,
    theme: &GuiTheme,
    kit: &Kit,
    syn: &SyntaxTheme,
    place: CardPlace,
) -> El {
    let cid = c.id;
    let tag_color = tag_color(&c.label, theme);
    let folded = place == CardPlace::Diff && comment_fold::is_folded(c);
    let mut card = col()
        .key(format!("inline-comment-{cid}"))
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(4.0)
        .fill(theme.comment_bg)
        // An outline all round, in the theme's colour for it, sets a card apart from the code
        // around it in every theme; its label keeps the colour.
        .border(1.0, theme.comment_border)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                // In a narrow side panel the buttons go on the next line, never past the
                // card's edge.
                .flex_wrap()
                .children((place == CardPlace::Diff).then(|| fold_button(cid, folded, theme, kit)))
                .child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(tag_icon(
                            s.comment_labels.icon(&c.label),
                            tag_color,
                            theme.ui_semibold(kit).size,
                        ))
                        .child(
                            text(display_name(&c.label))
                                .key(format!("inline-comment-tag-{cid}"))
                                .font(theme.ui_semibold(kit))
                                .color(tag_color),
                        ),
                )
                .children(
                    c.blocking.then(|| {
                        blocking_chip(format!("inline-comment-blocking-{cid}"), theme, kit)
                    }),
                )
                .child(
                    text(format!("({})", c.state.as_str()))
                        .key(format!("inline-comment-state-{cid}"))
                        .font(theme.small(kit))
                        .color(theme.muted),
                )
                .child(el().grow(1.0))
                // A comment published to GitHub says so where its Edit button would be. The
                // buttons stay together when the heading wraps.
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(if c.github_comment_id.is_some() {
                            published_controls(s, c, theme, kit)
                        } else {
                            row()
                                .key(format!("edit-btn-{cid}"))
                                .role("button")
                                .label("Edit comment")
                                .help("Edit the comment")
                                .px(6.0)
                                .py(2.0)
                                .radius(4.0)
                                .fill(theme.panel)
                                .cursor(Cursor::Pointer)
                                .on_press(move |st: &mut AppState, tx: &mut Tx| {
                                    st.open_comment_editor(cid);
                                    if st.composer_open {
                                        tx.focus_when_shown(COMPOSER_INPUT_KEY, false);
                                    }
                                })
                                .child(text("Edit").font(theme.small(kit)).color(theme.muted))
                        })
                        .child(if c.state != CommentState::Resolved {
                            row()
                                .key(format!("resolve-btn-{cid}"))
                                .role("button")
                                .label("Resolve comment")
                                .px(6.0)
                                .py(2.0)
                                .radius(4.0)
                                .fill(theme.good.alpha(0.2))
                                .cursor(Cursor::Pointer)
                                .on_press(move |st: &mut AppState| st.resolve_comment(cid))
                                .child(text("Resolve").font(theme.small(kit)).color(theme.good))
                        } else {
                            row()
                                .key(format!("reopen-btn-{cid}"))
                                .role("button")
                                .label("Reopen comment")
                                .px(6.0)
                                .py(2.0)
                                .radius(4.0)
                                .fill(theme.panel)
                                .cursor(Cursor::Pointer)
                                .on_press(move |st: &mut AppState| st.reopen_comment(cid))
                                .child(text("Reopen").font(theme.small(kit)).color(theme.muted))
                        }),
                ),
        )
        // When it was written and last edited, on a line of its own so the heading keeps
        // its buttons in a narrow panel; the full times on hover. A folded card adds what
        // it folds away: its replies and the first line of its text.
        .child(if folded {
            folded_line(s, c, theme, kit)
        } else {
            text(s.clock.card_line(c.created_at, c.edited_at))
                .key(format!("comment-times-{cid}"))
                .help(s.clock.card_tooltip(c.created_at, c.edited_at))
                .font(theme.small(kit))
                .color(theme.muted)
        });
    if folded {
        return card;
    }
    card = card.child(render_comment_body(
        s,
        &c.body,
        "comment-body",
        theme.ui(kit),
        theme,
        kit,
        syn,
    ));

    for reply in &c.replies {
        card = card.child(
            col()
                .key(format!("reply-{}", reply.id))
                .w_full()
                .min_w(0.0)
                .pl(12.0)
                .gap(2.0)
                .child(
                    row()
                        .gap(6.0)
                        .child(
                            text(format!(
                                "↳ {} ({})",
                                reply.author_name,
                                reply.author_kind.as_str()
                            ))
                            .font(theme.small(kit))
                            .color(theme.muted),
                        )
                        .child(
                            text(format!("· {}", s.clock.short(reply.created_at)))
                                .key(format!("reply-time-{}", reply.id))
                                .help(s.clock.full(reply.created_at))
                                .font(theme.small(kit))
                                .color(theme.muted),
                        ),
                )
                .child(render_comment_body(
                    s,
                    &reply.body,
                    "reply-body",
                    theme.small(kit),
                    theme,
                    kit,
                    syn,
                )),
        );
    }

    card
}

fn inspector_tab_key(tab: InspectorTab) -> &'static str {
    match tab {
        InspectorTab::Comments => "tab-comments",
        InspectorTab::AstSymbols => "tab-ast",
        InspectorTab::PrAndIssues => "tab-pr-jira",
        InspectorTab::FileInfo => "tab-file-info",
        InspectorTab::Assistant => "tab-assistant",
    }
}

/// The File Info tab in Repo View, from the one core row model
/// (`workspace_view::file_info_rows` plus the dossier's rows). A dossier's recent commit is
/// pressable and opens in the commit inspector; the rest is read-only.
fn render_file_info_body(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    if s.file_info.is_empty() {
        return row()
            .w_full()
            .gap(10.0)
            .child(
                text("File")
                    .w(84.0)
                    .font(theme.small(kit))
                    .color(theme.muted),
            )
            .child(
                text("Select a repository file to see what it is.")
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate()
                    .font(theme.small(kit))
                    .color(theme.ink),
            );
    }
    s.file_info
        .iter()
        .enumerate()
        .fold(col().w_full().gap(6.0), |body, (index, info)| {
            if info.heading {
                return body.child(
                    text(info.value.clone())
                        .px(6.0)
                        .py(4.0)
                        .font(theme.section_heading(kit))
                        .color(theme.ink_secondary),
                );
            }
            let selected = s.file_info_cursor == index && s.focused_pane() == FocusPane::Inspector;
            if info.file_history {
                let action = row()
                    .key(format!("file-info-row-{index}"))
                    .w_full()
                    .gap(10.0)
                    .on_press(move |st: &mut AppState| {
                        st.file_info_cursor = index;
                        st.show_file_history();
                    })
                    .child(
                        text(info.label)
                            .w(84.0)
                            .font(theme.small(kit))
                            .color(theme.muted),
                    )
                    .child(
                        text(info.value.clone())
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate()
                            .font(theme.small(kit))
                            .color(theme.accent),
                    );
                return body.child(if selected {
                    action
                        .fill(theme.selected_bg)
                        .border(1.0, theme.border_focus)
                } else {
                    action
                });
            }
            let value = if info.blame {
                crate::links_ui::linked_text(s, &info.value, theme)
                    .key("file-info-blame")
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate()
                    .font(theme.small(kit))
                    .color(theme.ink)
                    .cursor(Cursor::Pointer)
                    .help("Show who last changed each line (B)")
                    .on_press(move |st: &mut AppState| {
                        st.file_info_cursor = index;
                        st.show_blame();
                    })
            } else {
                match &info.commit {
                    Some(oid) => {
                        let oid = oid.clone();
                        crate::links_ui::linked_text(s, &info.value, theme)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate()
                            .font(theme.small(kit))
                            .color(theme.ink)
                            .cursor(Cursor::Pointer)
                            .on_press(move |st: &mut AppState| {
                                st.file_info_cursor = index;
                                st.open_commit(oid.clone());
                            })
                    }
                    None => text(info.value.clone())
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate()
                        .font(theme.small(kit))
                        .color(theme.ink),
                }
            };
            let mut row = row()
                .key(format!("file-info-row-{index}"))
                .w_full()
                .gap(10.0)
                .on_press(move |st: &mut AppState| {
                    st.file_info_cursor = index;
                })
                .child(
                    text(info.label)
                        .w(84.0)
                        .font(theme.small(kit))
                        .color(theme.muted),
                )
                .child(value);
            if selected {
                row = row.fill(theme.selected_bg).border(1.0, theme.border_focus);
            }
            body.child(row)
        })
}

fn render_inspector(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let tab_btn = |id: &'static str, label: &'static str, tab: InspectorTab| {
        let active = s.inspector_tab == tab;
        row()
            .key(id)
            .px(8.0)
            .py(4.0)
            .radius(4.0)
            .fill(if active { theme.selected_bg } else { theme.bar })
            .on_press(move |st: &mut AppState| st.show_inspector_tab(tab))
            .child(text(label).font(theme.small(kit)).color(if active {
                theme.accent
            } else {
                theme.muted
            }))
    };

    let mut body = col().w_full().padding(8.0).gap(6.0);
    match s.inspector_tab {
        // The symbols tab pins its filter above its own scrolling list.
        InspectorTab::AstSymbols => {}
        InspectorTab::Comments => {
            body = body.child(crate::comments_ui::render_comments_tab(s, theme, kit));
        }
        InspectorTab::PrAndIssues => {
            body = body.child(render_pr_and_issues_body(s, theme, kit));
        }
        InspectorTab::FileInfo => {
            body = body.child(render_file_info_body(s, theme, kit));
        }
        InspectorTab::Assistant => {
            body = body.child(render_assistant_body(s, theme, kit));
        }
    }

    let mut tab_row = wrap_when_enlarged(
        row()
            .w_full()
            .padding(8.0)
            .gap(6.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle),
        theme,
    );
    for tab in InspectorTab::tabs_for(s.view()) {
        tab_row = tab_row.child(tab_btn(inspector_tab_key(*tab), tab.label(), *tab));
    }

    // Code Mode sets its tab apart with an amber edge.
    let code = s.code_mode() && s.inspector_tab == InspectorTab::Assistant;
    let pane = col()
        .key(SIDE_PANEL_KEY)
        .w(s.inspector_width)
        .h_full()
        .fill(theme.panel)
        .border_sides(
            if code {
                [2.0, 2.0, 2.0, 2.0]
            } else {
                [0.0, 0.0, 0.0, 1.0]
            },
            if code { theme.warn } else { theme.border },
        )
        .child(tab_row)
        .child(if s.inspector_tab == InspectorTab::AstSymbols {
            render_symbols_tab(s, theme, kit)
        } else {
            kit.scroll_bar(track_side_panel_scroll(
                col()
                    .key(SIDE_PANEL_SCROLL_KEY)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(body),
                s,
            ))
        });
    pane_region(pane, FocusPane::Inspector, "Side panel", s, theme)
}

fn render_status_bar(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let msg = s.status_message.as_deref().unwrap_or(if s.queue.page.open {
        if cfg!(target_os = "macos") {
            "Review Queue · ↑ ↓ select · Enter open · o browser · [ ] views · f filter · r refresh · z snooze · u bring back · ⌘\\ views · Esc back"
        } else {
            "Review Queue · ↑ ↓ select · Enter open · o browser · [ ] views · f filter · r refresh · z snooze · u bring back · Ctrl+\\ views · Esc back"
        }
    } else if s.start_page_open {
        if cfg!(target_os = "macos") {
            "Start page · Esc back to review · o open a repository · # open a pull request · ⌘K palette"
        } else {
            "Start page · Esc back to review · o open a repository · # open a pull request · Ctrl+K palette"
        }
    } else if s.shows_start_page() {
        if cfg!(target_os = "macos") {
            "No repository open · o open a repository · # open a pull request · ⌘K palette"
        } else {
            "No repository open · o open a repository · # open a pull request · Ctrl+K palette"
        }
    } else if s.view() == WorkspaceView::Repo {
        "Tab panes · j/k move · Enter open · gd/K definition · D line in Review · \\ / gv Review · i side panel · ⌘C copy · ⌘K palette · r reload"
    } else {
        "Tab panes · j/k move · n/p hunk · v review file · x review hunk · c comment · s split/unified · i side panel · ⌘C copy · ⌘K palette · r reload"
    });
    let mut bar = row()
        .key("status-bar")
        .w_full()
        .px(12.0)
        .py(4.0)
        .fill(theme.bar)
        .border_sides([1.0, 0.0, 0.0, 0.0], theme.border);
    // External work on its way comes first; the key hints give way to it.
    bar = match crate::activity_ui::status_indicator(s, theme, kit) {
        Some(indicator) => {
            let bar = bar.gap(8.0).center_y().child(indicator);
            match s.status_message.as_deref() {
                Some(msg) => bar.child(crate::activity_ui::separator(theme)).child(
                    text(msg)
                        .truncate()
                        .min_w(0.0)
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
                None => bar,
            }
        }
        None => bar.child(text(msg).font(theme.small(kit)).color(theme.muted)),
    };
    // A single-commit review is opened from the command line (`--mode commit --commit <REV>`)
    // and has no mode button in the toolbar, so the active mode is named here.
    if matches!(s.config.target, DiffTarget::SingleCommit { .. }) {
        bar = bar.gap(12.0).child(el().grow(1.0)).child(
            text(s.config.target.label())
                .key("status-target")
                .font(theme.small(kit))
                .color(theme.accent),
        );
    }
    bar
}

fn mount_palette(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    if !s.palette_open {
        return;
    }

    let scrim = el()
        .key("palette-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(theme.scrim)
        .on_press(|st: &mut AppState| st.palette_open = false);

    let input = TextInput::new(&s.palette_query)
        .label("Command palette filter")
        .placeholder("Jump to files, changed AST symbols, or commands…")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.palette_query)
        .on_change(|st: &mut AppState, tx| {
            st.palette_index = 0;
            tx.scroll_to_y(PALETTE_SCROLL_KEY, 0.0);
        })
        .build(kit);

    let list = col().w_full().py(4.0).gap(2.0);
    let (rows, version) = s.palette_rows_versioned();
    let list = if rows.is_empty() {
        list
    } else {
        // An entry: one row of text and its padding, until the row has been laid out.
        let estimate = theme.fonts.ui.line_height + 12.0;
        let (theme, kit) = (theme.clone(), kit.clone());
        let keys = rows.clone();
        list.key("palette-rows")
            .growth(rows_land_at_once())
            .virtual_rows(
                rows.len(),
                estimate,
                move |_: &AppState, index| match keys.get(index) {
                    Some(PaletteRow::Heading(group)) => {
                        Cow::Owned(format!("palette-heading-{}", group.heading()))
                    }
                    Some(PaletteRow::Entry(entry)) => Cow::Owned(crate::palette_row_key(entry)),
                    None => Cow::Borrowed(""),
                },
                move |st: &AppState, index| palette_row_el(st, &rows, index, &theme, &kit),
            )
            .virtual_rows_version(version)
            // Typing scrolls the list to its top; nothing else moves it but the selection.
            .no_scroll_anchor()
    };

    let dialog = col()
        .key("command-palette")
        .role("dialog")
        .label("Command palette")
        .w(580.0)
        .h(430.0)
        .radius(9.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .clip_rounded(9.0)
        .on_press(|_: &mut AppState| {})
        // The search field keeps the focus, and the list keys reach the palette before it.
        .on_key_preview(crate::palette_key)
        .child(
            row()
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .border_sides([0.0, 0.0, 1.0, 0.0], theme.border)
                .child(text("›").font(theme.ui_semibold(kit)).color(theme.muted))
                .child(
                    col()
                        .key(PALETTE_INPUT_KEY)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(input),
                ),
        )
        .child(
            kit.scroll_bar(
                col()
                    .key(PALETTE_SCROLL_KEY)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(list),
            ),
        );

    let layer = col()
        .key("palette-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(52.0)
        .items_center()
        .child(dialog);

    overlays.push(scrim);
    overlays.push(layer);
}

/// Row `index` of the command palette's list: a group's heading or an entry.
fn palette_row_el(
    s: &AppState,
    rows: &PaletteRows,
    index: usize,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let entry_index = match rows.get(index) {
        Some(PaletteRow::Heading(group)) => {
            // The space around a heading is the row's own, so the list can place rows it has
            // not built.
            return col().w_full().pt(6.0).pb(2.0).child(
                text(group.heading())
                    .px(12.0)
                    .font(theme.section_heading(kit))
                    .color(theme.muted),
            );
        }
        Some(PaletteRow::Entry(entry_index)) => entry_index,
        None => return el(),
    };
    let Some(entry) = rows.entries().get(entry_index) else {
        return el();
    };
    let selected = s.palette_index.min(rows.entries().len().saturating_sub(1));
    let action = entry.action.clone();
    let mut r = row()
        .key(crate::palette_row_key(entry_index))
        .w_full()
        .px(12.0)
        .py(6.0)
        .center_y()
        .fill(if entry_index == selected {
            theme.selected_bg
        } else {
            theme.bg
        })
        .on_press(move |st: &mut AppState| st.execute_palette_action(action.clone()))
        .child(
            text(entry.label.clone())
                .font(theme.ui(kit))
                .color(theme.ink),
        )
        .child(el().grow(1.0));
    if let Some(hint) = &entry.hint {
        r = r.child(
            text(hint.clone())
                .font(theme.mono_small(kit))
                .color(theme.muted),
        );
    }
    r
}

/// The repository search and the textual references list: one dialog, whose rows and status
/// line come from [`glintdiff_core::search::SearchView`].
fn mount_search(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    if !s.search_open {
        return;
    }
    let Some(search) = &s.search else {
        return;
    };
    let is_text = search.is_text();
    let scrim = el()
        .key("search-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(theme.scrim)
        .on_press(|st: &mut AppState| st.close_search());

    let heading = if is_text {
        "Search Repository".to_string()
    } else {
        search.request.title().to_string()
    };

    let mut card = col()
        .key("repo-search")
        .role("dialog")
        .label(heading.clone())
        .w(760.0)
        .h(470.0)
        .radius(9.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .clip_rounded(9.0)
        .on_press(|_: &mut AppState| {})
        .on_key_preview(crate::search_key)
        .child(
            row()
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .border_sides([0.0, 0.0, 1.0, 0.0], theme.border)
                .child(text(heading).font(theme.ui_semibold(kit)).color(theme.ink)),
        );

    if is_text
        && s.is_read_only_browse()
        && let Some(note) = glintdiff_core::refs::browse_search_note(s.browse_ref())
    {
        card = card.child(
            row().w_full().px(12.0).py(6.0).child(
                text(note)
                    .key("repo-search-scope")
                    .font(theme.small(kit))
                    .color(theme.warn),
            ),
        );
    }

    if is_text {
        let input = TextInput::new(&s.search_input)
            .label("Repository search query")
            .placeholder("Search the repository…")
            .width(None)
            .on_edit(|st: &mut AppState| &mut st.search_input)
            .on_change(|st: &mut AppState, _| st.sync_search_input())
            .build(kit);
        card = card.child(
            row()
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(8.0)
                .center_y()
                .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
                .child(text("›").font(theme.ui_semibold(kit)).color(theme.muted))
                .child(
                    col()
                        .key(crate::SEARCH_INPUT_KEY)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(input),
                ),
        );
    }

    let status = search.status_line();
    let hint = if is_text {
        "Enter: search or open · Tab/Shift-Tab or ↑/↓: select · Alt-r: regex · Alt-c: case · Esc: close"
    } else {
        "Enter: open · Tab/Shift-Tab or ↑/↓: select · Esc: close"
    };
    let mut status_row = row()
        .w_full()
        .px(12.0)
        .py(6.0)
        .gap(10.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
        .child(
            col().grow(1.0).min_w(0.0).gap(2.0).child(
                text(status)
                    .truncate()
                    .font(theme.small(kit))
                    .color(theme.muted),
            ),
        );
    if is_text {
        // The two query settings, as chips: a press asks the query again with the other
        // setting, as `Alt-c` and `Alt-r` do in the terminal app.
        let options = search.query().cloned().unwrap_or_default().options;
        let chip = |key: &'static str, label: &'static str, on: bool| {
            row()
                .key(key)
                .px(6.0)
                .py(2.0)
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .fill(if on { theme.selected_bg } else { theme.bar })
                .border(
                    1.0,
                    if on {
                        theme.accent
                    } else {
                        theme.border_subtle
                    },
                )
                .child(text(label).font(theme.mono_small(kit)).color(if on {
                    theme.accent
                } else {
                    theme.muted
                }))
        };
        status_row = status_row
            .child(
                chip("search-regex", ".*", options.regex)
                    .on_press(|st: &mut AppState| crate::toggle_search_option(st, true)),
            )
            .child(
                chip("search-case", "Aa", options.case_sensitive)
                    .on_press(|st: &mut AppState| crate::toggle_search_option(st, false)),
            );
    }
    card = card.child(
        col()
            .w_full()
            .border_sides([0.0, 0.0, 1.0, 0.0], theme.border_subtle)
            .child(status_row.border_sides([0.0, 0.0, 0.0, 0.0], theme.border_subtle))
            .child(
                row()
                    .w_full()
                    .px(12.0)
                    .pb(6.0)
                    .child(text(hint).font(theme.mono_small(kit)).color(theme.muted)),
            ),
    );

    let count = search.results.len();
    let list = match s.search_rows_versioned() {
        Some((rows, version)) if count > 0 => {
            let estimate = theme.fonts.ui.line_height + 12.0;
            let (theme, kit) = (theme.clone(), kit.clone());
            let keys = rows.clone();
            col()
                .w_full()
                .py(4.0)
                .gap(2.0)
                .key("search-rows")
                .growth(rows_land_at_once())
                .virtual_rows(
                    count,
                    estimate,
                    move |_: &AppState, index| {
                        Cow::Owned(keys.key(index).unwrap_or("").to_string())
                    },
                    move |st: &AppState, index| search_row_el(st, &rows, index, &theme, &kit),
                )
                .virtual_rows_version(version)
        }
        _ => col().w_full().padding(12.0).child(
            text(if search.running {
                "Searching…"
            } else {
                "No matches."
            })
            .font(theme.small(kit))
            .color(theme.muted),
        ),
    };

    card = card.child(
        kit.scroll_bar(
            col()
                .key(crate::SEARCH_SCROLL_KEY)
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(list),
        ),
    );

    let layer = col()
        .key("search-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(52.0)
        .items_center()
        .child(card);

    overlays.push(scrim);
    overlays.push(layer);
}

/// One row of the search list: `path:line`, the match marked, and the line it is on. The row
/// is keyed by the match, and its press names that match, never the row's place in the list.
fn search_row_el(
    s: &AppState,
    rows: &crate::rows::SearchRows,
    index: usize,
    theme: &GuiTheme,
    kit: &Kit,
) -> El {
    let Some(search) = &s.search else {
        return el();
    };
    let Some(found) = search.results.get(index) else {
        return el();
    };
    let selected = index == search.selected;
    let (path, line, column) = (found.path.clone(), found.line, found.column);
    let mut spans: Vec<El> = Vec::new();
    spans.push(
        text(found.place())
            .font(theme.mono_small(kit))
            .color(theme.info),
    );
    if found.is_definition {
        spans.push(text("def").font(theme.mono_small(kit)).color(theme.muted));
    }
    let (before, matched, after) = match found.highlight() {
        Some((start, length))
            if found.line_text.is_char_boundary(start)
                && found.line_text.is_char_boundary(start + length) =>
        {
            (
                found.line_text[..start].to_string(),
                found.line_text[start..start + length].to_string(),
                found.line_text[start + length..].to_string(),
            )
        }
        _ => (found.line_text.clone(), String::new(), String::new()),
    };
    // The line is one run of text with the match inside it: no gaps around the match.
    let mut line_text: Vec<El> = Vec::new();
    line_text.push(text(before).font(theme.mono_small(kit)).color(theme.muted));
    if !matched.is_empty() {
        line_text.push(
            text(matched)
                .font(theme.mono_small(kit))
                .color(theme.on_accent)
                .fill(theme.accent),
        );
    }
    line_text.push(text(after).font(theme.mono_small(kit)).color(theme.muted));
    spans.push(row().gap(0.0).center_y().children(line_text));
    row()
        .key(rows.key(index).unwrap_or_default())
        .w_full()
        .px(10.0)
        .py(4.0)
        .gap(8.0)
        .center_y()
        .fill(if selected {
            theme.selected_bg
        } else {
            theme.bg
        })
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut AppState| {
            st.select_search_result(&path, line, column);
        })
        .children(spans)
}

fn mount_composer(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    if !s.composer_open {
        return;
    }

    let scrim = el()
        .key("composer-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(theme.scrim)
        .on_press(|st: &mut AppState| {
            st.composer_open = false;
            st.composer_body = rune::TextEdit::default();
        });

    let input = TextInput::new(&s.composer_body)
        .label("Review comment")
        .placeholder("Write actionable review feedback…")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.composer_body)
        // `nit:` and the space after it, typed at the start, pick the label (`LabelPick`).
        .on_change(|st: &mut AppState, _: &mut Tx| {
            if st.composer_body.is_composing() {
                return;
            }
            if st
                .composer_label
                .edited(&st.composer_body.text, &st.comment_labels)
            {
                st.composer_body.clear();
            }
        })
        // A paste into the empty field takes the label from a prefix it starts with.
        .on_input_paste(
            |st: &mut AppState, content: &rune::ClipboardContent, _: &mut Tx| {
                let Some(rest) = st.composer_label.pasted(
                    &st.composer_body.text,
                    content.text(),
                    &st.comment_labels,
                ) else {
                    return false;
                };
                // `paste`, not `insert`: it cleans the text as a paste is cleaned, line breaks out
                // of this one-line field.
                st.composer_body.paste(rest);
                st.composer_label
                    .edited(&st.composer_body.text, &st.comment_labels);
                true
            },
        )
        .on_submit(|st: &mut AppState, _| st.submit_composer())
        .build(kit);

    // An edit names the comment's own file, which need not be the one in the pane.
    let path = match &s.composer_editing {
        Some(target) => target.path.as_deref(),
        None => s.selected_path.as_deref(),
    };
    let anchor = match (path, s.composer_line) {
        // A line of the old file is not the line of that number the reviewer sees at right.
        (Some(p), Some(l)) if s.composer_side == DiffSide::Old => format!("{p}:{l} (old side)"),
        (Some(p), Some(l)) => format!("{p}:{l}"),
        (Some(p), None) => p.to_string(),
        _ => "branch".to_string(),
    };

    let dialog = col()
        .key("comment-composer")
        .role("dialog")
        .label(if s.composer_editing.is_some() {
            "Edit review comment"
        } else {
            "New review comment"
        })
        .w(540.0)
        .radius(9.0)
        .padding(14.0)
        .gap(10.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .on_press(|_: &mut AppState| {})
        // `Esc` and `Tab` reach the composer before its focused field.
        .on_key_preview(|st: &mut AppState, e: &KeyEvent, _: &mut Tx| crate::composer_key(st, e))
        .child(
            row().w_full().center_y().gap(8.0).child(
                text(if s.composer_editing.is_some() {
                    format!("Edit comment on {anchor}")
                } else {
                    format!("Comment on {anchor}")
                })
                .key("composer-title")
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
            ),
        )
        .child(render_composer_tags(
            &s.composer_label,
            &s.comment_labels,
            theme,
            kit,
        ))
        .child(col().key(COMPOSER_INPUT_KEY).w_full().child(input))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(el().grow(1.0))
                .child(
                    row()
                        .key("composer-cancel")
                        .px(10.0)
                        .py(5.0)
                        .radius(5.0)
                        .fill(theme.panel)
                        .on_press(|st: &mut AppState| {
                            st.composer_open = false;
                            st.composer_body = rune::TextEdit::default();
                        })
                        .child(text("Cancel").font(theme.small(kit)).color(theme.muted)),
                )
                .child(
                    row()
                        .key("composer-save")
                        .px(12.0)
                        .py(5.0)
                        .radius(5.0)
                        .fill(theme.accent)
                        .on_press(|st: &mut AppState| st.submit_composer())
                        .child(
                            text(if s.composer_editing.is_some() {
                                "Save Edit"
                            } else {
                                "Save Comment"
                            })
                            .font(theme.small(kit))
                            .color(theme.on_accent),
                        ),
                ),
        );

    let layer = col()
        .key("composer-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(88.0)
        .items_center()
        .child(dialog);

    overlays.push(scrim);
    overlays.push(layer);
}

/// The composer's labels as one row, each its icon and its name: the selected one filled and
/// outlined in its colour and named in it, each other one a muted word, and after them
/// `Blocking`, a checkbox that says in words whether the comment blocks. A press selects that label; `Tab` cycles them from the focused
/// field (`composer_key`). The icon tells the labels apart and the fill and the outline say
/// which is selected, where the colours do not.
fn render_composer_tags(pick: &LabelPick, labels: &LabelSet, theme: &GuiTheme, kit: &Kit) -> El {
    let selected = pick.label();
    let mut tags = row()
        .key("composer-tags")
        .role("radiogroup")
        .label("Comment label")
        // A press on a label leaves the keyboard in the comment field.
        .preserve_focus_on_press(true)
        // Labels the dialog has no room for go on the next line, never past its edge.
        .flex_wrap()
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .padding(2.0)
        .radius(6.0)
        .border(1.0, theme.border_subtle);
    for choice in labels.choices() {
        let tag = choice.name;
        let color = tag_color(tag, theme);
        let on = tag == selected;
        let name = tag.to_string();
        let mut segment = row()
            .key(composer_tag_key(tag))
            .role("radio")
            .label(display_name(tag))
            .checked(on)
            .px(8.0)
            .py(3.0)
            .gap(5.0)
            .center_y()
            .radius(4.0)
            .on_press(move |st: &mut AppState| st.composer_label.select(&name));
        // One weight for every tag, so a change of selection moves none of them.
        let label_font = theme.small(kit);
        segment = if on {
            segment.fill(color.alpha(0.2)).border(1.0, color)
        } else {
            segment.border(1.0, Color::TRANSPARENT)
        }
        .child(tag_icon(choice.icon, color, label_font.size))
        .child(
            text(display_name(tag))
                .key(format!("{}-label", composer_tag_key(tag)))
                .font(label_font)
                .color(if on { color } else { theme.muted }),
        );
        tags = tags.child(segment);
    }
    // A comment that blocks says so in words, beside the row, and a press there (or `Ctrl-B`
    // from the field) makes it block or stop blocking, whatever the label.
    let blocks = pick.blocks(labels);
    row().w_full().gap(8.0).center_y().child(tags).child(
        row()
            .key("composer-blocking-toggle")
            .role("checkbox")
            .label("Blocking")
            .checked(blocks)
            .help("Make the comment block, or stop it blocking (Ctrl-B)")
            .preserve_focus_on_press(true)
            .px(6.0)
            .py(2.0)
            .radius(4.0)
            .border(
                1.0,
                if blocks {
                    theme.crit
                } else {
                    theme.border_subtle
                },
            )
            .on_press(|st: &mut AppState| st.composer_label.toggle_blocking(&st.comment_labels))
            .child(
                text("Blocking")
                    .key(if blocks {
                        "composer-blocking"
                    } else {
                        "composer-not-blocking"
                    })
                    .font(if blocks {
                        theme.ui_semibold(kit)
                    } else {
                        theme.small(kit)
                    })
                    .color(if blocks { theme.crit } else { theme.muted }),
            ),
    )
}

/// The key of a tag's segment in the composer's row of tags.
pub(crate) fn composer_tag_key(label: &str) -> String {
    format!("composer-tag-{label}")
}

/// The icon in a tag's colour that stands before its name, `size` points square: a shape per
/// tag, so the tags differ by more than their colour. Drawn like the alert icons of a Markdown
/// preview.
pub(crate) fn tag_icon(icon: LabelIcon, color: Color, size: f32) -> El {
    rune::icon(tag_icon_of(icon), size)
        .color(color)
        .a11y_hidden()
}

/// The shape of each tag's icon.
pub(crate) const fn tag_icon_of(icon: LabelIcon) -> &'static rune::Icon {
    match icon {
        LabelIcon::Stop => &TAG_BLOCKER,
        LabelIcon::Pencil => &TAG_CHANGE,
        LabelIcon::Question => &TAG_QUESTION,
        LabelIcon::Dot => &TAG_NIT,
        LabelIcon::Comment => &TAG_COMMENT,
        LabelIcon::Star => &TAG_STAR,
        LabelIcon::Lightbulb => &TAG_LIGHTBULB,
        LabelIcon::Note => &TAG_NOTE,
        LabelIcon::Check => &TAG_CHECK,
        LabelIcon::Bookmark => &TAG_BOOKMARK,
        LabelIcon::Flag => &TAG_FLAG,
        LabelIcon::Neutral => &TAG_NEUTRAL,
    }
}

/// A round speech bubble with three dots: a remark. Round, where Question's is square.
static TAG_COMMENT: rune::Icon = crate::markdown_ui::outline_icon!(
    "glintdiff-tag-comment",
    r#"<path d="M8 2.25C11.6 2.25 14 4.3 14 6.9C14 9.5 11.6 11.5 8 11.5C7.2 11.5 6.5 11.4 5.8 11.2L3 13.25V10.3C2.4 9.3 2 8.15 2 6.9C2 4.3 4.4 2.25 8 2.25Z"/><circle cx="5.5" cy="6.9" r="0.55" fill="currentColor"/><circle cx="8" cy="6.9" r="0.55" fill="currentColor"/><circle cx="10.5" cy="6.9" r="0.55" fill="currentColor"/>"#
);
/// A five-pointed star.
static TAG_STAR: rune::Icon = crate::markdown_ui::outline_icon!(
    "glintdiff-tag-star",
    r#"<path d="M8 1.75L9.85 5.6L14 6.15L10.95 9L11.75 13.15L8 11.1L4.25 13.15L5.05 9L2 6.15L6.15 5.6Z"/>"#
);
/// A light bulb: an idea.
static TAG_LIGHTBULB: rune::Icon = crate::markdown_ui::outline_icon!(
    "glintdiff-tag-lightbulb",
    r#"<path d="M5.75 11.25C5.75 9.5 3.75 8.75 3.75 6A4.25 4.25 0 0 1 12.25 6C12.25 8.75 10.25 9.5 10.25 11.25Z"/><path d="M6 13.25H10"/><path d="M6.75 14.75H9.25"/>"#
);
/// A page with a folded corner and two lines of text.
static TAG_NOTE: rune::Icon = crate::markdown_ui::outline_icon!(
    "glintdiff-tag-note",
    r#"<path d="M3.25 1.75H9.75L12.75 4.75V14.25H3.25Z"/><path d="M9.75 1.75V4.75H12.75"/><path d="M5.5 8H10.5"/><path d="M5.5 10.75H10.5"/>"#
);
/// A tick in a circle.
static TAG_CHECK: rune::Icon = crate::markdown_ui::outline_icon!(
    "glintdiff-tag-check",
    r#"<circle cx="8" cy="8" r="6.25"/><path d="M5.25 8.25L7.25 10.25L10.75 6"/>"#
);
/// A bookmark ribbon.
static TAG_BOOKMARK: rune::Icon = crate::markdown_ui::outline_icon!(
    "glintdiff-tag-bookmark",
    r#"<path d="M4 1.75H12V14.25L8 11L4 14.25Z"/>"#
);
/// A flag on a pole.
static TAG_FLAG: rune::Icon = crate::markdown_ui::outline_icon!(
    "glintdiff-tag-flag",
    r#"<path d="M3.5 14.5V1.75"/><path d="M3.5 2.25H12.5L10.5 5.5L12.5 8.75H3.5"/>"#
);

/// An octagon with an exclamation mark: stop.
static TAG_BLOCKER: rune::Icon = crate::markdown_ui::outline_icon!(
    "glintdiff-tag-blocker",
    r#"<path d="M5.4 1.75H10.6L14.25 5.4V10.6L10.6 14.25H5.4L1.75 10.6V5.4Z"/><path d="M8 4.75V8.5"/><circle cx="8" cy="11" r="0.5" fill="currentColor"/>"#
);
/// A pencil: an edit is asked for.
static TAG_CHANGE: rune::Icon = crate::markdown_ui::outline_icon!(
    "glintdiff-tag-change",
    r#"<path d="M10.75 2.5L13.5 5.25L5.5 13.25H2.75V10.5Z"/><path d="M9 4.25L11.75 7"/>"#
);
/// A speech bubble with a question mark.
static TAG_QUESTION: rune::Icon = crate::markdown_ui::outline_icon!(
    "glintdiff-tag-question",
    r#"<path d="M2 2.75H14V11H8.5L5.25 13.75V11H2Z"/><path d="M6.4 5.6A1.6 1.6 0 1 1 8.75 7C8.25 7.3 8 7.6 8 8.1"/><circle cx="8" cy="9.6" r="0.45" fill="currentColor"/>"#
);
/// A circle with a small dot: the minor one.
static TAG_NIT: rune::Icon = crate::markdown_ui::outline_icon!(
    "glintdiff-tag-nit",
    r#"<circle cx="8" cy="8" r="6.25"/><circle cx="8" cy="8" r="1.6" fill="currentColor"/>"#
);

/// A tag outline: a label without an icon of its own.
static TAG_NEUTRAL: rune::Icon = crate::markdown_ui::outline_icon!(
    "glintdiff-tag-neutral",
    r#"<path d="M2.25 2.25H8.25L13.75 7.75L7.75 13.75L2.25 8.25Z"/><circle cx="5.25" cy="5.25" r="0.75" fill="currentColor"/>"#
);

fn render_pr_and_issues_body(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let mut stack = col().key("pr-jira-body").w_full().gap(8.0);

    let mut actions = row().w_full().gap(6.0).child(
        row()
            .key("btn-sync-external")
            .px(8.0)
            .py(4.0)
            .radius(5.0)
            .fill(theme.bar)
            .border(1.0, theme.border_subtle)
            .on_press(|st: &mut AppState| st.sync_external())
            .child(
                text("Sync PR & Jira")
                    .font(theme.small(kit))
                    .color(theme.ink),
            ),
    );
    if s.external.pull_request.is_some() {
        actions = actions.child(
            row()
                .key("btn-open-publish")
                .px(8.0)
                .py(4.0)
                .radius(5.0)
                .fill(theme.accent)
                .on_press(|st: &mut AppState, tx: &mut Tx| {
                    st.open_publish_modal();
                    if st.publish_open {
                        tx.focus_when_shown(PUBLISH_INPUT_KEY, false);
                    }
                })
                .child(
                    text("Publish Review…")
                        .font(theme.small(kit))
                        .color(theme.on_accent),
                ),
        );
    }
    stack = stack.child(actions);

    if let Some(ref pr) = s.external.pull_request {
        let mut pr_card = col()
            .key("pr-card")
            .w_full()
            .padding(8.0)
            .gap(5.0)
            .radius(6.0)
            .fill(theme.bg)
            .border(1.0, theme.border_subtle)
            .child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(
                        link_label(format!("PR #{}", pr.number), Some(&pr.url), theme)
                            .key("pr-link")
                            .font(theme.ui_semibold(kit))
                            .color(theme.accent),
                    )
                    .child(
                        text(format!("[{}]", pr.state.to_uppercase()))
                            .font(theme.mono_small(kit))
                            .color(theme.good),
                    ),
            )
            .child(
                linked_text(s, &pr.title, theme)
                    .key("pr-title")
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.ink),
            )
            .child(
                text(format!("{} ← {}", pr.base_ref, pr.head_ref))
                    .font(theme.mono_small(kit))
                    .color(theme.muted),
            );

        // The description, rendered from the Markdown it is written in.
        let syn = syntax_theme(theme, kit);
        if let Some(description) = crate::description_ui::render(s, theme, kit, &syn) {
            pr_card = pr_card.child(description);
        }

        if !pr.checks.is_empty() {
            pr_card = pr_card.child(
                text(format!("CI CHECKS ({})", pr.checks.len()))
                    .mt(4.0)
                    .font(theme.section_heading(kit))
                    .color(theme.muted),
            );
            for (idx, chk) in pr.checks.iter().enumerate() {
                let badge = chk.badge();
                let color = match badge {
                    "✓" => theme.good,
                    "✗" => theme.crit,
                    "◔" => theme.warn,
                    _ => theme.muted,
                };
                pr_card = pr_card.child(
                    row()
                        .key(format!("pr-check-{idx}"))
                        .w_full()
                        .gap(6.0)
                        .child(text(badge).font(theme.mono_small(kit)).color(color))
                        .child(
                            col().grow(1.0).min_w(0.0).child(
                                text(chk.name.clone())
                                    .font(theme.small(kit))
                                    .color(theme.ink_secondary),
                            ),
                        ),
                );
            }
        }

        // What the discussion could not bring this time: a cap, or a part GitHub did not
        // answer for.
        for (index, note) in pr.discussion.notes().into_iter().enumerate() {
            pr_card = pr_card.child(
                text(note)
                    .key(format!("pr-discussion-note-{index}"))
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.warn),
            );
        }

        if !pr.threads.is_empty() {
            pr_card = pr_card.child(
                text(format!("PR THREADS ({})", pr.threads.len()))
                    .mt(4.0)
                    .font(theme.section_heading(kit))
                    .color(theme.muted),
            );
            for (idx, th) in pr.threads.iter().enumerate() {
                let thread_id = th.id.clone();
                let mut place = row().w_full().gap(6.0).center_y().child(
                    text(glintdiff_core::review_threads::location_label(th))
                        .truncate()
                        .min_w(0.0)
                        .shrink()
                        .font(theme.mono_small(kit))
                        .color(theme.accent),
                );
                if th.is_resolved {
                    place = place.child(text("resolved").font(theme.small(kit)).color(theme.good));
                }
                let mut thread = col()
                    .key(format!("pr-thread-{idx}"))
                    .w_full()
                    .padding(6.0)
                    .gap(2.0)
                    .radius(4.0)
                    .fill(theme.panel)
                    .cursor(Cursor::Pointer)
                    .on_background_press(move |st: &mut AppState, tx: &mut Tx| {
                        if st.acts_on_drawn_repository() {
                            st.jump_to_pr_thread(&thread_id, Some(tx));
                        }
                    })
                    .child(place);
                // The first comment of the thread, as Markdown under its author.
                if let Some(first) = th.comments.first() {
                    let replies = th.comments.len() - 1;
                    thread = thread
                        .child(
                            text(match replies {
                                0 => format!("@{}", first.author),
                                1 => format!("@{} · 1 reply", first.author),
                                n => format!("@{} · {n} replies", first.author),
                            })
                            .font(rune::TextStyle {
                                weight: 600.0,
                                ..theme.small(kit)
                            })
                            .color(theme.ink_secondary),
                        )
                        .child(render_comment_body(
                            s,
                            &first.body,
                            "pr-thread-body",
                            theme.small(kit),
                            theme,
                            kit,
                            &syn,
                        ));
                }
                pr_card = pr_card.child(thread);
            }
        }

        // Review summaries and conversation comments, in the order they were written.
        let entries = pr.discussion_entries();
        if !entries.is_empty() {
            pr_card = pr_card.child(
                text(format!("DISCUSSION ({})", entries.len()))
                    .mt(4.0)
                    .font(theme.section_heading(kit))
                    .color(theme.muted),
            );
            for (idx, entry) in entries.iter().enumerate() {
                let mut heading = row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .flex_wrap()
                    .child(
                        text(format!("@{} {}", entry.author(), entry.phrase()))
                            .font(rune::TextStyle {
                                weight: 600.0,
                                ..theme.small(kit)
                            })
                            .color(theme.ink_secondary),
                    )
                    .child(
                        text(s.clock.short(entry.at()))
                            .help(s.clock.full(entry.at()))
                            .font(theme.small(kit))
                            .color(theme.muted),
                    );
                if let Some(url) = entry
                    .url()
                    .filter(|u| glintdiff_core::references::is_http_url(u))
                {
                    heading = heading.child(el().grow(1.0)).child(
                        link_label("Open", Some(url), theme)
                            .key(format!("pr-discussion-open-{idx}"))
                            .font(theme.small(kit)),
                    );
                }
                let mut item = col()
                    .key(format!("pr-discussion-{idx}"))
                    .w_full()
                    .padding(6.0)
                    .gap(2.0)
                    .radius(4.0)
                    .fill(theme.panel)
                    .child(heading);
                if !entry.body().trim().is_empty() {
                    item = item.child(render_comment_body(
                        s,
                        entry.body(),
                        "pr-discussion-body",
                        theme.small(kit),
                        theme,
                        kit,
                        &syn,
                    ));
                }
                pr_card = pr_card.child(item);
            }
        }

        stack = stack.child(pr_card);
    } else if s.is_syncing_external() {
        stack = stack.child(crate::activity_ui::indicator(
            "pr-sync-activity",
            &glintdiff_core::activity::Activity::syncing_context(),
            0,
            theme,
            kit,
        ));
    } else {
        stack = stack.child(
            text("No cached PR for this branch. Press S or click Sync PR & Jira.")
                .wrap()
                .font(theme.small(kit))
                .color(theme.muted),
        );
    }

    stack = stack.child(render_issue_rows(s, theme, kit));
    stack
}

/// The review's issues: the primary issue first, then every other reference. Each key is a
/// link, says where it was found, and can be pinned as the primary issue.
fn render_issue_rows(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let mut stack = col().key("issue-rows").w_full().gap(8.0);
    let rows = s.external.issue_rows();
    let cleared = s.external.issue_pin == IssuePin::Cleared;

    let small_button = |key: String, label: &str, pin: IssuePin| {
        let label_key = format!("{key}-label");
        row()
            .key(key)
            .px(7.0)
            .py(2.0)
            .radius(5.0)
            .fill(theme.bar)
            .border(1.0, theme.border_subtle)
            .cursor(Cursor::Pointer)
            .on_press(move |st: &mut AppState| st.set_issue_pin(pin.clone()))
            .child(
                text(label)
                    .key(label_key)
                    .font(theme.small(kit))
                    .color(theme.ink_secondary),
            )
    };
    let heading = |label: String| {
        text(label)
            .font(theme.section_heading(kit))
            .color(theme.muted)
    };

    if rows.is_empty() {
        return stack.child(
            text("No issue references in the branch name, the commits or the pull request.")
                .key("issue-none")
                .wrap()
                .font(theme.small(kit))
                .color(theme.muted),
        );
    }
    if cleared {
        stack = stack.child(
            row()
                .key("issue-cleared")
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    col().grow(1.0).min_w(0.0).child(
                        text("No primary issue (cleared by you).")
                            .wrap()
                            .font(theme.small(kit))
                            .color(theme.warn),
                    ),
                )
                .child(small_button(
                    "btn-issue-auto".to_string(),
                    "Deduce again",
                    IssuePin::Auto,
                )),
        );
    }

    let related = rows.iter().filter(|r| !r.primary).count();
    for (idx, issue) in rows.iter().enumerate() {
        if issue.primary {
            stack = stack.child(
                row()
                    .key("issue-primary-heading")
                    .w_full()
                    .center_y()
                    .child(heading("PRIMARY ISSUE".to_string()))
                    .child(el().grow(1.0))
                    .child(small_button(
                        "btn-issue-clear".to_string(),
                        "No primary issue",
                        IssuePin::Cleared,
                    )),
            );
        } else if idx == rows.len() - related {
            stack = stack.child(heading(format!("RELATED ({related})")));
        }

        let mut head = row().w_full().gap(6.0).center_y();
        if issue.pinned {
            head = head.child(text("★").font(theme.small(kit)).color(theme.warn));
        }
        head = head.child(
            link_label(issue.key.to_string(), issue.url, theme)
                .key(format!("issue-link-{idx}"))
                .font(theme.ui_semibold(kit))
                .color(theme.accent),
        );
        if let Some(details) = issue.details {
            head = head.child(
                text(format!("[{}]", details.state.label()))
                    .font(theme.mono_small(kit))
                    .color(theme.warn),
            );
            if let Some(kind) = details.kind_badge() {
                head = head.child(text(kind).font(theme.small(kit)).color(theme.muted));
            }
        }
        head = head.child(el().grow(1.0)).child(if issue.pinned {
            small_button(format!("issue-pin-{idx}"), "Unpin", IssuePin::Auto)
        } else {
            small_button(
                format!("issue-pin-{idx}"),
                "Pin",
                IssuePin::Pinned(issue.key.to_string()),
            )
        });

        let mut card = col()
            .key(format!("issue-card-{idx}"))
            .w_full()
            .padding(8.0)
            .gap(4.0)
            .radius(6.0)
            .fill(theme.bg)
            .border(1.0, theme.border_subtle)
            .child(head);

        if let Some(details) = issue.details {
            card = card.child(
                linked_text(s, &details.title, theme)
                    .wrap()
                    .font(theme.small(kit))
                    .color(theme.ink),
            );
        }
        let origin = if issue.url.is_some() {
            issue.origin.clone()
        } else {
            format!("{} · no link", issue.origin)
        };
        card = card.child(
            text(origin)
                .key(format!("issue-origin-{idx}"))
                .wrap()
                .font(theme.small(kit))
                .color(theme.muted),
        );

        if let Some(details) = issue.details {
            let body = details
                .acceptance_criteria_md
                .as_deref()
                .or(Some(details.description_md.as_str()))
                .filter(|b| !b.is_empty());
            if let Some(body) = body {
                card = card.child(
                    linked_text(s, body, theme)
                        .wrap()
                        .font(theme.small(kit))
                        .color(theme.ink_secondary),
                );
            }
            for (d_idx, doc) in details.linked_docs.iter().enumerate() {
                let mut doc_el = col()
                    .key(format!("issue-{idx}-doc-{d_idx}"))
                    .w_full()
                    .padding(6.0)
                    .gap(2.0)
                    .radius(4.0)
                    .fill(theme.panel)
                    .child(
                        link_label(format!("Spec: {}", doc.title), Some(&doc.url), theme)
                            .font(theme.small(kit))
                            .color(theme.accent),
                    );
                if let Some(ref ex) = doc.excerpt_md {
                    doc_el = doc_el.child(
                        text(ex.clone())
                            .wrap()
                            .font(theme.small(kit))
                            .color(theme.muted),
                    );
                }
                card = card.child(doc_el);
            }
        }

        stack = stack.child(card);
    }
    stack
}

fn mount_publish_modal(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    if !s.publish_open {
        return;
    }
    let Some(ref pr) = s.external.pull_request else {
        return;
    };

    let preview = build_publish_request_from_comments(
        pr.number,
        s.publish_verdict,
        "",
        &s.all_comments,
        &s.comment_labels,
    );
    let verdict_color = match s.publish_verdict {
        ReviewVerdict::Approve => theme.good,
        ReviewVerdict::RequestChanges => theme.crit,
        ReviewVerdict::Comment => theme.accent,
    };

    let scrim = el()
        .key("publish-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(theme.scrim)
        .on_press(|st: &mut AppState| {
            st.publish_open = false;
            st.publish_summary = rune::TextEdit::default();
        });

    let input = TextInput::new(&s.publish_summary)
        .label("Review summary")
        .placeholder("Optional overall review summary for GitHub…")
        .width(None)
        .on_edit(|st: &mut AppState| &mut st.publish_summary)
        .on_submit(|st: &mut AppState, _| st.submit_publish_review())
        .build(kit);

    let dialog = col()
        .key("publish-review-dialog")
        .role("dialog")
        .label("Confirm publish pull request review")
        .w(560.0)
        .radius(9.0)
        .padding(14.0)
        .gap(10.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .on_press(|_: &mut AppState| {})
        // `Esc` and `Tab` reach the dialog before its focused field.
        .on_key_preview(|st: &mut AppState, e: &KeyEvent, _: &mut Tx| crate::publish_key(st, e))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(
                    text(format!("Publish Review to PR #{}", pr.number))
                        .font(theme.ui_semibold(kit))
                        .color(theme.ink),
                )
                .child(el().grow(1.0))
                .child(
                    row()
                        .key("publish-verdict-btn")
                        .px(8.0)
                        .py(3.0)
                        .radius(4.0)
                        .fill(verdict_color.alpha(0.2))
                        .on_press(|st: &mut AppState| {
                            st.publish_verdict = st.publish_verdict.next()
                        })
                        .child(
                            text(format!("[{}]", s.publish_verdict.label().to_uppercase()))
                                .font(theme.small(kit))
                                .color(verdict_color),
                        ),
                ),
        )
        .child(
            text(format!(
                "{} — {}",
                pr.title,
                s.publish_defaults.sending_line(preview.comments.len())
            ))
            .key("publish-sending")
            .wrap()
            .font(theme.small(kit))
            .color(theme.muted),
        )
        // Why the dialog opened on its verdict, and a warning while it approves anyway.
        .children(s.publish_defaults.reason().map(|reason| {
            text(reason)
                .key("publish-blocking-reason")
                .wrap()
                .font(theme.small(kit))
                .color(theme.crit)
        }))
        .children(
            s.publish_defaults
                .warning(s.publish_verdict)
                .map(|warning| {
                    text(warning)
                        .key("publish-approve-warning")
                        .wrap()
                        .font(theme.ui_semibold(kit))
                        .color(theme.warn)
                }),
        )
        .child(col().key(PUBLISH_INPUT_KEY).w_full().child(input))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(el().grow(1.0))
                .child(
                    row()
                        .key("publish-cancel")
                        .px(10.0)
                        .py(5.0)
                        .radius(5.0)
                        .fill(theme.panel)
                        .on_press(|st: &mut AppState| {
                            st.publish_open = false;
                            st.publish_summary = rune::TextEdit::default();
                        })
                        .child(text("Cancel").font(theme.small(kit)).color(theme.muted)),
                )
                .child(
                    row()
                        .key("publish-confirm")
                        .px(12.0)
                        .py(5.0)
                        .radius(5.0)
                        .fill(verdict_color)
                        .on_press(|st: &mut AppState| st.submit_publish_review())
                        .child(
                            text("Publish to GitHub")
                                .font(theme.small(kit))
                                .color(theme.on_accent),
                        ),
                ),
        );

    let layer = col()
        .key("publish-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(88.0)
        .items_center()
        .child(dialog);

    overlays.push(scrim);
    overlays.push(layer);
}

fn mount_def_picker(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let Some(ref picker) = s.def_picker else {
        return;
    };

    let scrim = el()
        .key("def-picker-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(theme.scrim)
        .on_press(|st: &mut AppState| st.def_picker = None);

    let mut list = col().w_full().gap(3.0);
    for (idx, m) in picker.matches.iter().take(12).enumerate() {
        let active = idx == picker.selected;
        let m_clone = m.clone();
        let peek_only = picker.peek_only;
        let badge = if m.is_changed_file { "diff" } else { "repo" };

        let mut row_el = row()
            .key(format!("def-match-{idx}"))
            .w_full()
            .px(10.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .radius(5.0)
            .fill(if active {
                theme.selected_bg
            } else {
                theme.panel
            })
            .border(
                1.0,
                if active {
                    theme.accent
                } else {
                    theme.border_subtle
                },
            )
            .on_press(move |st: &mut AppState, tx: &mut Tx| {
                st.def_picker = None;
                if peek_only || !m_clone.is_changed_file {
                    st.open_peek_snippet(&m_clone);
                } else {
                    st.navigate_to_target(
                        m_clone.path.clone(),
                        m_clone.line,
                        m_clone.side,
                        true,
                        Some(tx),
                    );
                }
            })
            .child(
                text(m.kind.short_label())
                    .font(theme.mono_small(kit))
                    .color(theme.accent),
            )
            .child(
                text(m.qualified_name())
                    .font(theme.ui_semibold(kit))
                    .color(theme.ink),
            )
            .child(
                text(format!("{}:{}", m.path, m.line))
                    .font(theme.mono_small(kit))
                    .color(theme.ink_secondary),
            )
            .child(el().grow(1.0))
            .child(text(badge).font(theme.mono_small(kit)).color(theme.muted));
        if let Some(sig) = &m.signature {
            let short = if sig.chars().count() > 40 {
                format!("{}…", sig.chars().take(39).collect::<String>())
            } else {
                sig.clone()
            };
            row_el = row_el.child(text(short).font(theme.mono_small(kit)).color(theme.muted));
        }
        list = list.child(row_el);
    }

    let dialog = col()
        .key("def-picker-dialog")
        .role("dialog")
        .label("Choose symbol definition")
        .w(680.0)
        .radius(9.0)
        .padding(14.0)
        .gap(10.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .on_press(|_: &mut AppState| {})
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text(format!(
                        "Definitions for `{}` ({})",
                        picker.query_name,
                        picker.matches.len()
                    ))
                    .font(theme.ui_semibold(kit))
                    .color(theme.ink),
                )
                .child(el().grow(1.0))
                .child(
                    text("Enter: open  ·  e: $EDITOR  ·  Esc: close")
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
        )
        .child(
            col()
                .w_full()
                .max_h(340.0)
                .scroll(ScrollSpec::default())
                .child(list),
        );

    let layer = col()
        .key("def-picker-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(84.0)
        .items_center()
        .child(dialog);

    overlays.push(scrim);
    overlays.push(layer);
}

fn mount_peek_modal(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    let Some(ref snippet) = s.peek_snippet else {
        return;
    };
    let syn = syntax_theme(theme, kit);
    let sym = &snippet.symbol;

    let scrim = el()
        .key("peek-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(theme.scrim)
        .on_press(|st: &mut AppState| st.peek_snippet = None);

    let mut code_col = col()
        .w_full()
        .radius(6.0)
        .fill(theme.panel)
        .border(1.0, theme.border_subtle)
        .py(4.0);

    if snippet.truncated {
        code_col = code_col.child(
            text("File truncated or binary — press e to open in $EDITOR.")
                .padding(10.0)
                .font(theme.small(kit))
                .color(theme.warn),
        );
    } else {
        for (idx, line_text) in snippet.lines.iter().enumerate() {
            let line_no = snippet.start_line + idx as u32;
            let is_target = line_no == snippet.target_line;
            let hl = s.peek_highlights.get(idx).map(Vec::as_slice).unwrap_or(&[]);
            let mut lr = row().w_full().px(8.0).py(1.0).gap(8.0).fill(if is_target {
                theme.accent.alpha(0.18)
            } else {
                theme.panel
            });
            if is_target {
                lr = lr.border_sides([0.0, 0.0, 0.0, 2.0], theme.accent);
            }
            lr = lr
                .child(
                    text(format!("{line_no:>4}"))
                        .font(theme.mono_small(kit))
                        .color(if is_target { theme.accent } else { theme.muted }),
                )
                .child(col().grow(1.0).min_w(0.0).child(diff_code_el(
                    line_text,
                    hl,
                    &[],
                    &syn,
                    theme.ink,
                    theme.panel,
                    theme.mono(kit),
                )));
            code_col = code_col.child(lr);
        }
    }

    let edit_path = snippet.path.clone();
    let edit_line = snippet.target_line;
    let jump_sym = sym.clone();

    let mut actions = row().w_full().gap(8.0).center_y().child(el().grow(1.0));
    if sym.is_changed_file {
        actions = actions.child(
            row()
                .key("peek-jump-diff")
                .px(10.0)
                .py(5.0)
                .radius(5.0)
                .fill(theme.accent)
                .on_press(move |st: &mut AppState, tx: &mut Tx| {
                    st.peek_snippet = None;
                    st.navigate_to_target(
                        jump_sym.path.clone(),
                        jump_sym.line,
                        jump_sym.side,
                        true,
                        Some(tx),
                    );
                })
                .child(
                    text("Jump in Diff")
                        .font(theme.small(kit))
                        .color(theme.on_accent),
                ),
        );
    }
    actions = actions
        .child(
            row()
                .key("peek-open-editor")
                .px(10.0)
                .py(5.0)
                .radius(5.0)
                .fill(theme.bar)
                .border(1.0, theme.border_subtle)
                .on_press(move |st: &mut AppState| {
                    st.peek_snippet = None;
                    st.open_path_in_editor(&edit_path, edit_line);
                })
                .child(
                    text("Open in Editor (e)")
                        .font(theme.small(kit))
                        .color(theme.ink),
                ),
        )
        .child(
            row()
                .key("peek-close")
                .px(10.0)
                .py(5.0)
                .radius(5.0)
                .fill(theme.panel)
                .on_press(|st: &mut AppState| st.peek_snippet = None)
                .child(
                    text("Close (Esc)")
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
        );

    let mut dialog = col()
        .key("peek-definition-dialog")
        .role("dialog")
        .label("Definition peek")
        .w(740.0)
        .radius(9.0)
        .padding(14.0)
        .gap(8.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .on_press(|_: &mut AppState| {})
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    text(sym.kind.short_label())
                        .font(theme.mono_small(kit))
                        .color(theme.accent),
                )
                .child(
                    text(sym.qualified_name())
                        .font(theme.ui_semibold(kit))
                        .color(theme.ink),
                )
                .child(el().grow(1.0))
                .child(
                    text(format!(
                        "{}:{}  ({})",
                        snippet.path,
                        snippet.target_line,
                        sym.origin.short_label()
                    ))
                    .font(theme.mono_small(kit))
                    .color(theme.muted),
                ),
        );

    if let Some(doc) = &sym.doc_comment {
        dialog = dialog.child(
            text(doc.clone())
                .wrap()
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        );
    }

    dialog = dialog
        .child(
            col()
                .w_full()
                .max_h(360.0)
                .scroll(ScrollSpec::default())
                .child(code_col),
        )
        .child(actions);

    let layer = col()
        .key("peek-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(72.0)
        .items_center()
        .child(dialog);

    overlays.push(scrim);
    overlays.push(layer);
}

fn mount_theme_picker(
    s: &AppState,
    theme: &GuiTheme,
    kit: &Kit,
    system_dark: bool,
    overlays: &mut Vec<El>,
) {
    if !s.theme_picker_open {
        return;
    }

    let entries = s.theme_picker_entries(system_dark);
    let selected = s.theme_picker_index.min(entries.len().saturating_sub(1));

    let scrim = el()
        .key("theme-picker-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(theme.scrim)
        .on_press(|st: &mut AppState| st.cancel_theme_picker());

    let mut list = col().w_full().padding(8.0).gap(4.0);
    let mut last_group: Option<ThemePickerGroup> = None;

    for (idx, entry) in entries.iter().enumerate() {
        if last_group != Some(entry.group) {
            last_group = Some(entry.group);
            list = list.child(
                text(entry.group.heading())
                    .mt(if idx == 0 { 2.0 } else { 8.0 })
                    .mb(2.0)
                    .px(8.0)
                    .font(theme.section_heading(kit))
                    .color(theme.muted),
            );
        }

        let is_active = s.theme_spec.eq_ignore_ascii_case(&entry.spec);
        let is_selected = idx == selected;
        let spec_click = entry.spec.clone();
        let spec_hover = entry.spec.clone();

        let p = &entry.preview_theme;
        let swatch = |c: Color| {
            el().w(14.0)
                .h(14.0)
                .radius(3.0)
                .fill(c)
                .border(1.0, theme.border_subtle)
        };
        let dot = |c: Color| el().w(7.0).h(7.0).radius(3.5).fill(c);

        let card = row()
            .key(format!("theme-card-{}", entry.spec))
            .w_full()
            .px(10.0)
            .py(7.0)
            .gap(10.0)
            .radius(6.0)
            .center_y()
            .cursor(Cursor::Pointer)
            .fill(if is_selected {
                theme.selected_bg
            } else {
                theme.panel
            })
            .border(
                1.0,
                if is_active {
                    theme.accent
                } else {
                    theme.border_subtle
                },
            )
            .on_hover_change(move |st: &mut AppState, inside: bool, _tx: &mut Tx| {
                if inside && st.theme_picker_open {
                    st.theme_picker_index = idx;
                    st.preview_theme_spec(&spec_hover, system_dark);
                }
            })
            .on_press(move |st: &mut AppState| {
                st.commit_theme_picker(spec_click.clone(), system_dark);
            })
            .child(
                row()
                    .gap(3.0)
                    .center_y()
                    .child(swatch(from_rgb(p.chrome.bg)))
                    .child(swatch(from_rgb(p.chrome.panel)))
                    .child(swatch(from_rgb(p.chrome.accent)))
                    .child(swatch(from_rgb(p.diff.add_sign)))
                    .child(swatch(from_rgb(p.diff.del_sign))),
            )
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .clip_rounded(0.0)
                    .child(
                        text(entry.label.clone())
                            .truncate()
                            .font(theme.ui_semibold(kit))
                            .color(theme.ink),
                    )
                    .child(
                        text(entry.subtitle.clone())
                            .truncate()
                            .font(theme.small(kit))
                            .color(theme.muted),
                    ),
            )
            .child(
                row()
                    .gap(3.0)
                    .center_y()
                    .child(dot(from_rgb(p.syntax.keyword)))
                    .child(dot(from_rgb(p.syntax.string)))
                    .child(dot(from_rgb(p.syntax.function))),
            )
            .child(
                text(if is_active { "✓" } else { " " })
                    .font(theme.ui_semibold(kit))
                    .color(theme.accent),
            );

        list = list.child(card);
    }

    let dialog = col()
        .key("theme-picker")
        .role("dialog")
        .label("Choose color theme")
        .w(440.0)
        .h(500.0)
        .radius(9.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .clip_rounded(9.0)
        .on_press(|_: &mut AppState| {})
        .child(
            row()
                .w_full()
                .px(14.0)
                .py(10.0)
                .center_y()
                .border_sides([0.0, 0.0, 1.0, 0.0], theme.border)
                .child(
                    text("Color Theme")
                        .font(theme.ui_semibold(kit))
                        .color(theme.ink),
                )
                .child(el().grow(1.0))
                .child(
                    text("Hover or ↑↓ to preview · Enter apply · Esc cancel")
                        .font(theme.small(kit))
                        .color(theme.muted),
                ),
        )
        .child(
            kit.scroll_bar(
                col()
                    .key("theme-picker-scroll")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(list),
            ),
        );

    let layer = col()
        .key("theme-picker-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(52.0)
        .pr(16.0)
        .items_end()
        .child(dialog);

    overlays.push(scrim);
    overlays.push(layer);
}

fn mount_about_modal(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    if !s.about_open {
        return;
    }

    let scrim = el()
        .key("about-scrim")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(theme.scrim)
        .on_press(|st: &mut AppState| st.about_open = false);

    let dialog = col()
        .key("about-dialog")
        .role("dialog")
        .label("About GlintDiff")
        .w(420.0)
        .radius(10.0)
        .padding(20.0)
        .gap(12.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .on_press(|_: &mut AppState| {})
        .child(
            row()
                .w_full()
                .gap(10.0)
                .center_y()
                .child(
                    row().px(10.0).py(5.0).radius(6.0).fill(theme.accent).child(
                        text("GlintDiff")
                            .font(theme.ui_semibold(kit))
                            .color(theme.on_accent),
                    ),
                )
                .child(
                    col()
                        .gap(2.0)
                        .child(
                            text(format!("Version {}", glintdiff_core::APP_VERSION))
                                .font(theme.ui_semibold(kit))
                                .color(theme.ink),
                        )
                        .child(
                            text(format!("Commit {}", glintdiff_core::APP_GIT_SHA))
                                .font(theme.mono_small(kit))
                                .color(theme.muted),
                        ),
                ),
        )
        .child(
            text("Fast, low-memory Git branch review tool built in Rust with native GPU rendering (Rune) and a shared SQLite review store.")
                .wrap()
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        )
        .child(
            row()
                .w_full()
                .gap(10.0)
                .center_y()
                .child(
                    text("License: MIT")
                        .font(theme.small(kit))
                        .color(theme.muted),
                )
                .child(el().grow(1.0))
                .child(
                    row()
                        .key("about-repo-link")
                        .px(8.0)
                        .py(4.0)
                        .radius(5.0)
                        .fill(theme.panel)
                        .border(1.0, theme.border_subtle)
                        .cursor(Cursor::Pointer)
                        .on_press(|_st: &mut AppState, tx: &mut Tx| {
                            let _ = tx.open_url(glintdiff_core::APP_REPO_URL);
                        })
                        .child(
                            text("github.com/niklasfp/glintdiff ↗")
                                .font(theme.small(kit))
                                .color(theme.accent),
                        ),
                ),
        )
        .child(
            row()
                .w_full()
                .child(el().grow(1.0))
                .child(
                    row()
                        .key("about-close")
                        .px(14.0)
                        .py(5.0)
                        .radius(5.0)
                        .fill(theme.accent)
                        .cursor(Cursor::Pointer)
                        .on_press(|st: &mut AppState| st.about_open = false)
                        .child(
                            text("Close")
                                .font(theme.small(kit))
                                .color(theme.on_accent),
                        ),
                ),
        );

    let layer = col()
        .key("about-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(96.0)
        .items_center()
        .child(dialog);

    overlays.push(scrim);
    overlays.push(layer);
}

fn derived_status_color(status: DerivedStatus, theme: &GuiTheme) -> Color {
    theme.status_color(status)
}

pub(crate) fn tag_color(label: &str, theme: &GuiTheme) -> Color {
    theme.tag_color(label)
}

/// "Blocking" beside a comment's label when it blocks: a blocking comment says so in words,
/// not only by its label's colour.
pub(crate) fn blocking_chip(key: String, theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .px(5.0)
        .py(1.0)
        .radius(4.0)
        .fill(theme.crit.alpha(0.15))
        .child(
            text("Blocking")
                .key(key)
                .font(theme.small(kit))
                .color(theme.crit),
        )
}
