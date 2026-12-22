//! The notice about a crash of an earlier run, and the report it offers.
//!
//! The reports are written and read by `glintdiff_core::crash`; this module holds what the
//! window shows of them.
//!
//! - **Read off the UI thread.** A window starts a `CrashCheck` that looks into the crash
//!   directory on a thread of its own; the notice appears when it answers. A headless render
//!   and a test never look at the reports of whoever runs them: a state has a check only after
//!   [`AppState::with_crash_check`] (the window) or [`AppState::with_crash_reports_in`] (a test).
//! - **Nothing is sent.** View shows the report as text that can be selected, Copy puts it on
//!   the clipboard, and Report on GitHub opens a new issue in the browser with the report in
//!   it, which the user still has to submit. Only that button uses the network, and only
//!   through the browser.
//! - **Seen once.** The first of those actions, or Dismiss, marks the report read (and any
//!   earlier unread ones with it), so it is not offered again. The notice stays until it is
//!   dismissed.

use std::path::{Path, PathBuf};

use glintdiff_core::crash::{self, CrashCheck, CrashNotice, CrashReport};
use glintdiff_core::worker::WorkerNotify;
use rune::{Cursor, El, ScrollSpec, Tx, col, el, row, text};
use rune_kit::Kit;

use crate::AppState;
use crate::theme::GuiTheme;

/// The name the reports of this app go by.
pub const CRASH_APP: &str = "glintdiff-gui";

/// Rune key of the notice.
pub const CRASH_NOTICE_KEY: &str = "crash-notice";
/// Rune key of the notice's View Report button.
pub const CRASH_VIEW_KEY: &str = "crash-view";
/// Rune key of the notice's Copy Report button.
pub const CRASH_COPY_KEY: &str = "crash-copy";
/// Rune key of the notice's Report on GitHub button.
pub const CRASH_REPORT_KEY: &str = "crash-report-github";
/// Rune key of the notice's Dismiss button.
pub const CRASH_DISMISS_KEY: &str = "crash-dismiss";
/// Rune key of the dialog that shows the report.
pub const CRASH_DIALOG_KEY: &str = "crash-dialog";
/// Rune key of the report's text in the dialog.
pub const CRASH_TEXT_KEY: &str = "crash-text";
/// Rune key of the dialog's Close button.
pub const CRASH_CLOSE_KEY: &str = "crash-close";

/// What the window knows about reports of earlier crashes.
#[derive(Default)]
pub struct CrashUi {
    /// The thread that looks for them, until it has answered.
    check: Option<CrashCheck>,
    /// The notice, while it shows.
    notice: Option<CrashNotice>,
    /// The dialog with the report is open.
    viewing: bool,
}

impl AppState {
    /// For a start that opens a window: looks for reports of earlier crashes in the crash
    /// directory, on a thread of its own. Without a crash directory there is nothing to do.
    pub fn with_crash_check(self) -> Self {
        match self.config_paths.crash_dir().map(Path::to_path_buf) {
            Some(dir) => self.with_crash_reports_in(dir),
            None => self,
        }
    }

    /// Looks for reports of earlier crashes in `dir`. A state that waits for its answers (a
    /// headless render, a test) has the answer when this returns.
    pub fn with_crash_reports_in(mut self, dir: PathBuf) -> Self {
        let check = CrashCheck::start(dir, CRASH_APP, self.repository.waker());
        if self.background.waits() {
            self.crash.notice = CrashNotice::new(check.wait());
        } else {
            self.crash.check = Some(check);
        }
        self
    }

    /// Attaches the window waker to a check that started before `setup`.
    pub(crate) fn set_crash_waker(&self, waker: WorkerNotify) {
        if let Some(check) = &self.crash.check {
            check.set_notify(waker);
        }
    }

    /// Takes the answer of the check. Returns whether there was one.
    pub(crate) fn poll_crash_check(&mut self) -> bool {
        let Some(answer) = self.crash.check.as_ref().and_then(CrashCheck::poll) else {
            return false;
        };
        self.crash.check = None;
        self.crash.notice = CrashNotice::new(answer);
        true
    }

    /// The report the notice is about, while it shows.
    pub fn crash_report(&self) -> Option<&CrashReport> {
        self.crash.notice.as_ref().map(CrashNotice::report)
    }

    /// How many earlier unread reports came with it.
    pub fn earlier_crash_reports(&self) -> usize {
        self.crash.notice.as_ref().map_or(0, CrashNotice::earlier)
    }

    /// Whether the dialog with the report is open.
    pub fn crash_report_open(&self) -> bool {
        self.crash.viewing && self.crash.notice.is_some()
    }

    /// Marks the reports of the notice read, once: they are not offered again.
    fn mark_crash_reports_read(&mut self) {
        let Some(notice) = &mut self.crash.notice else {
            return;
        };
        let paths = notice.take_paths_to_mark();
        if self.background.waits() {
            for path in paths {
                let _ = crash::mark_read(&path);
            }
        } else {
            crash::mark_read_in_background(paths);
        }
    }

    /// View Report: opens the dialog with the report.
    pub fn view_crash_report(&mut self) {
        if self.crash.notice.is_some() {
            self.crash.viewing = true;
            self.mark_crash_reports_read();
        }
    }

    /// Closes the dialog. The notice stays.
    pub fn close_crash_report(&mut self) {
        self.crash.viewing = false;
    }

    /// Copy Report: the text to put on the clipboard.
    pub fn crash_report_to_copy(&mut self) -> Option<String> {
        let text = self.crash_report()?.text.clone();
        self.mark_crash_reports_read();
        self.status_message = Some(crash::COPIED_MESSAGE.to_string());
        Some(text)
    }

    /// Report on GitHub: the address of a new issue with the report in it.
    pub fn crash_issue_url(&mut self) -> Option<String> {
        let url = self.crash.notice.as_ref()?.issue_url();
        self.mark_crash_reports_read();
        self.status_message = Some(crash::OPENED_MESSAGE.to_string());
        Some(url)
    }

    /// Dismiss: the notice goes, and the reports are not offered again.
    pub fn dismiss_crash_notice(&mut self) {
        self.mark_crash_reports_read();
        self.crash.notice = None;
        self.crash.viewing = false;
    }

    /// Shows the notice the scenes show (`crash::scene_notice`). Nothing is read or marked.
    pub(crate) fn crash_scene(&mut self, viewing: bool) {
        self.crash.check = None;
        self.crash.notice = Some(crash::scene_notice(CRASH_APP));
        self.crash.viewing = viewing;
    }
}

fn button(key: &'static str, label: &str, primary: bool, theme: &GuiTheme, kit: &Kit) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .px(10.0)
        .py(4.0)
        .radius(5.0)
        .cursor(Cursor::Pointer)
        .fill(if primary { theme.accent } else { theme.panel })
        .border(
            1.0,
            if primary {
                theme.accent
            } else {
                theme.border_subtle
            },
        )
        .child(
            text(label.to_string())
                .font(theme.small(kit))
                .color(if primary { theme.on_accent } else { theme.ink }),
        )
}

fn copy_report(st: &mut AppState, tx: &mut Tx) {
    if let Some(report) = st.crash_report_to_copy() {
        tx.copy(report);
    }
}

fn report_on_github(st: &mut AppState, tx: &mut Tx) {
    if let Some(url) = st.crash_issue_url()
        && let Err(e) = tx.open_url(&url)
    {
        st.status_message = Some(format!("Could not open the browser: {e}"));
    }
}

/// The notice under the title bar, on the start page and over a review alike.
pub fn render_crash_notice(s: &AppState, theme: &GuiTheme, kit: &Kit) -> Option<El> {
    let message = s.crash.notice.as_ref()?.sentence();
    Some(
        row()
            .key(CRASH_NOTICE_KEY)
            .role("alert")
            .label("Crash report")
            .w_full()
            .px(12.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .fill(theme.warn.alpha(0.16))
            .border_sides([0.0, 0.0, 1.0, 0.0], theme.warn)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .child(text(message).wrap().font(theme.small(kit)).color(theme.ink)),
            )
            .child(
                button(CRASH_VIEW_KEY, "View Report", true, theme, kit)
                    .on_press(|st: &mut AppState| st.view_crash_report()),
            )
            .child(button(CRASH_COPY_KEY, "Copy Report", false, theme, kit).on_press(copy_report))
            .child(
                button(CRASH_REPORT_KEY, "Report on GitHub…", false, theme, kit)
                    .on_press(report_on_github),
            )
            .child(
                button(CRASH_DISMISS_KEY, "Dismiss", false, theme, kit)
                    .on_press(|st: &mut AppState| st.dismiss_crash_notice()),
            ),
    )
}

/// The dialog with the report's text, which can be selected.
pub fn mount_crash_report(s: &AppState, theme: &GuiTheme, kit: &Kit, overlays: &mut Vec<El>) {
    if !s.crash_report_open() {
        return;
    }
    let Some(report) = s.crash_report() else {
        return;
    };

    let scrim = crate::dialog_ui::scrim("crash-scrim", theme);

    let dialog = col()
        .key(CRASH_DIALOG_KEY)
        .role("dialog")
        .label("Crash report")
        .w(720.0)
        .radius(10.0)
        .padding(18.0)
        .gap(10.0)
        .fill(theme.bg)
        .border(1.0, theme.border)
        .child(
            text("Crash report")
                .font(theme.ui_semibold(kit))
                .color(theme.ink),
        )
        .child(
            text(s.config_paths.display(&report.path))
                .wrap()
                .selectable(true)
                .font(theme.mono_small(kit))
                .color(theme.muted),
        )
        .child(
            kit.scroll_bar(
                col()
                    .key("crash-report-scroll")
                    .w_full()
                    .max_h(420.0)
                    .radius(6.0)
                    .fill(theme.panel)
                    .border(1.0, theme.border_subtle)
                    .scroll(ScrollSpec::default())
                    .child(
                        text(report.text.clone())
                            .key(CRASH_TEXT_KEY)
                            .wrap()
                            .selectable(true)
                            .padding(10.0)
                            .font(theme.mono_small(kit))
                            .color(theme.ink),
                    ),
            ),
        )
        .child(
            text(crash::REDACTION_NOTE)
                .wrap()
                .font(theme.small(kit))
                .color(theme.ink_secondary),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(el().grow(1.0))
                .child(
                    button("crash-dialog-copy", "Copy Report", false, theme, kit)
                        .on_press(copy_report),
                )
                .child(
                    button(
                        "crash-dialog-github",
                        "Report on GitHub…",
                        false,
                        theme,
                        kit,
                    )
                    .on_press(report_on_github),
                )
                .child(
                    button(CRASH_CLOSE_KEY, "Close", true, theme, kit)
                        .on_press(|st: &mut AppState| st.close_crash_report()),
                ),
        );

    let layer = col()
        .key("crash-layer")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .pt(72.0)
        .items_center()
        .child(crate::dialog_ui::modal(
            dialog,
            CRASH_DIALOG_KEY,
            AppState::close_crash_report,
        ));

    overlays.push(scrim);
    overlays.push(layer);
}
