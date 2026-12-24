//! The Overview as it is drawn: the head (what this is, how far the review is, what comes
//! next), the files as a map, and below them the text, the conversation and the facts in as
//! many columns as the window has room for. What it shows and does is in `overview_ui`.
//!
//! Every list that can be long (threads, comments, the conversation) builds the rows in view
//! only; the page is the one thing that scrolls.

use std::borrow::Cow;
use std::rc::Rc;

use glintdiff_core::comment_labels::display_name;
use glintdiff_core::focus::FocusPane;
use glintdiff_core::git::FileChangeStat;
use glintdiff_core::link_preview::card_line;
use glintdiff_core::overview::{self, SubjectKind, Tone, count};
use glintdiff_core::providers::{
    DiscussionEntry, IssueRow, PrReviewThread, PullRequestInfo, ReviewState,
};
use glintdiff_core::pull_request::{PullRequestKey, review_title};
use glintdiff_core::references::{IssuePin, is_http_url};
use glintdiff_core::review_queue::detail::CheckOutcome;
use glintdiff_core::review_scope;
use glintdiff_core::store::{CommentState, DerivedStatus, ReviewComment};
use glintdiff_core::{ReviewedFileEntry, comment_location, review_threads};
use rune::{
    Color, Cursor, El, Icon, Key, Mods, ScrollSpec, TextStyle, Tx, col, el, icon, row, text,
};
use rune_kit::Kit;
use rune_kit::syntax::SyntaxTheme;

use crate::AppState;
use crate::comments_ui::path_chars;
use crate::description_ui::{self, render_comment_body};
use crate::focus_ui::{OVERVIEW_PANE_KEY, OVERVIEW_SCROLL_KEY, pane_region};
use crate::frame_ui::{BRANCH_ICON, COMPARE_ICON, PULL_REQUEST_ICON};
use crate::links_ui::{link_label, linked_text, quiet_link};
use crate::markdown_ui::outline_icon;
use crate::overview_ui::{IssueLine, MapGroup, More, Narrower, OverviewPage, Said, map_lines};
use crate::theme::GuiTheme;

/// The page is this wide before its facts stand beside its text.
const TWO_COLUMNS: f32 = 900.0;
/// ... before the threads and the conversation have a column of their own.
const THREE_COLUMNS: f32 = 1160.0;
/// ... before each of the two has.
const FOUR_COLUMNS: f32 = 1720.0;
/// The width of the facts beside the text.
const ASIDE_WIDTH: f32 = 260.0;
const COLUMN_GAP: f32 = 40.0;
const SECTION_GAP: f32 = 28.0;
/// A description of more characters than this is cut where other sections come after it.
const LONG_DESCRIPTION: usize = 1400;
const CUT_DESCRIPTION_HEIGHT: f32 = 300.0;
/// Lines that are taller than that together, in the smallest font there is.
pub(crate) const FOLDED_LINES: usize = 40;
/// How many checks show before the rest is asked for.
const CHECKS_SHOWN: usize = 12;
/// How many commits and uncommitted files a list on this page has.
const LIST_SHOWN: usize = 8;
/// Threads, and comments of the reviewer, before the rest is one press away: something follows
/// below them.
const CARDS_SHOWN: usize = 20;
/// About how high a card is before it was laid out.
const CARD_ESTIMATE: f32 = 92.0;

static CHECK: Icon = outline_icon!(
    "glintdiff-state-good",
    r#"<path d="M3 8.5L6.5 12L13 4.5"/>"#
);
static CROSS: Icon = outline_icon!("glintdiff-state-bad", r#"<path d="M4 4L12 12M12 4L4 12"/>"#);
static WARNING: Icon = outline_icon!(
    "glintdiff-state-waiting",
    r#"<path d="M8 2.25L14.25 13.25H1.75Z"/><path d="M8 6.5V9.25"/><circle cx="8" cy="11.25" r="0.45" fill="currentColor"/>"#
);
static RUNNING: Icon = outline_icon!(
    "glintdiff-state-running",
    r#"<circle cx="8" cy="8" r="6"/><path d="M8 4.5V8L10.5 9.5"/>"#
);
static UNKNOWN: Icon = outline_icon!(
    "glintdiff-state-unknown",
    r#"<circle cx="8" cy="8" r="6"/><path d="M6.25 6.4A1.8 1.8 0 1 1 8 8.7V9.2"/><circle cx="8" cy="11.2" r="0.45" fill="currentColor"/>"#
);
static DASH: Icon = outline_icon!("glintdiff-state-neutral", r#"<path d="M4 8H12"/>"#);
/// A star with four points: the assistant.
static SPARK: Icon = outline_icon!(
    "glintdiff-assistant",
    r#"<path d="M8 1.75C8.6 5.6 10.4 7.4 14.25 8C10.4 8.6 8.6 10.4 8 14.25C7.4 10.4 5.6 8.6 1.75 8C5.6 7.4 7.4 5.6 8 1.75Z"/>"#
);

/// What every part of the page is drawn with. The rows of its lists keep a copy.
#[derive(Clone)]
struct Look {
    theme: GuiTheme,
    kit: Kit,
    syn: SyntaxTheme,
}

/// How much a press on a button does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Weight {
    Main,
    Plain,
    /// Text in the colour of a link.
    Quiet,
}

impl Look {
    fn title(&self) -> TextStyle {
        let ui = self.theme.ui_semibold(&self.kit);
        TextStyle {
            size: (ui.size * 1.75).round(),
            line_height: (ui.size * 2.25).round(),
            ..ui
        }
    }

    fn mono_title(&self) -> TextStyle {
        let title = self.title();
        TextStyle {
            size: (title.size * 0.94).round(),
            line_height: title.line_height,
            weight: 600.0,
            ..self.theme.mono(&self.kit)
        }
    }

    fn heading(&self) -> TextStyle {
        let ui = self.theme.ui_semibold(&self.kit);
        TextStyle {
            size: (ui.size * 1.08).round(),
            line_height: (ui.line_height * 1.08).round(),
            ..ui
        }
    }

    fn small_semibold(&self) -> TextStyle {
        TextStyle {
            weight: 600.0,
            ..self.theme.small(&self.kit)
        }
    }

    fn small(&self, words: impl Into<String>, color: Color) -> El {
        text(words.into())
            .font(self.theme.small(&self.kit))
            .color(color)
    }

    fn muted(&self, words: impl Into<String>) -> El {
        self.small(words, self.theme.muted)
    }

    fn mono_small(&self, words: impl Into<String>, color: Color) -> El {
        text(words.into())
            .font(self.theme.mono_small(&self.kit))
            .color(color)
    }

    /// A name of the repository on a line of prose: a branch, a folder.
    fn name_chip(&self, words: &str) -> El {
        row()
            .min_w(0.0)
            .shrink()
            .px(6.0)
            .py(1.0)
            .radius(4.0)
            .fill(self.theme.bar)
            .child(
                self.mono_small(words, self.theme.ink)
                    .truncate()
                    .min_w(0.0)
                    .help(words.to_string()),
            )
    }

    fn state_chip(&self, mark: &'static Icon, words: impl Into<String>, color: Color) -> El {
        let side = self.theme.fonts.small.line_height * 0.9;
        row()
            .px(9.0)
            .py(3.0)
            .gap(6.0)
            .center_y()
            .radius(20.0)
            .fill(color.alpha(0.14))
            .child(icon(mark, side).color(color).a11y_hidden())
            .child(text(words.into()).font(self.small_semibold()).color(color))
    }

    fn button(&self, key: impl Into<String>, label: &str, weight: Weight) -> El {
        let theme = &self.theme;
        let (ink, font) = match weight {
            Weight::Main => (theme.on_accent, theme.ui_semibold(&self.kit)),
            Weight::Plain => (theme.ink, theme.ui(&self.kit)),
            Weight::Quiet => (theme.accent, theme.small(&self.kit)),
        };
        let button = row()
            .key(key.into())
            .role("button")
            .label(label.to_string())
            .focusable(true)
            .keyboard_focus_only()
            .press_on_return()
            .center_y()
            .gap(8.0)
            .radius(6.0)
            .cursor(Cursor::Pointer)
            .min_w(0.0)
            .child(
                text(label.to_string())
                    .truncate()
                    .min_w(0.0)
                    .font(font)
                    .color(ink),
            );
        match weight {
            Weight::Main => button.px(14.0).py(7.0).fill(theme.accent),
            Weight::Plain => button
                .px(12.0)
                .py(6.0)
                .fill(theme.bg)
                .border(1.0, theme.border)
                .hover(theme.hover),
            Weight::Quiet => button.py(1.0),
        }
    }

    fn section(&self, key: &'static str, title: impl Into<String>) -> El {
        col().key(key).w_full().min_w(0.0).gap(10.0).child(
            text(title.into())
                .font(self.heading())
                .color(self.theme.ink),
        )
    }

    fn mark(&self, tone: Tone) -> El {
        let theme = &self.theme;
        let (mark, color) = match tone {
            Tone::Good => (&CHECK, theme.good),
            Tone::Waiting => (&WARNING, theme.warn),
            Tone::Bad => (&CROSS, theme.crit),
            Tone::Neutral => (&DASH, theme.muted),
            Tone::Unknown => (&UNKNOWN, theme.muted),
        };
        self.mark_icon(mark, color)
    }

    fn mark_icon(&self, mark: &'static Icon, color: Color) -> El {
        let side = (self.theme.fonts.small.line_height * 0.95).round();
        icon(mark, side).color(color).a11y_hidden()
    }

    fn avatar(&self, name: &str) -> El {
        let theme = &self.theme;
        // None of the colours that say how something stands.
        let colors = [
            theme.tag_question,
            theme.info,
            theme.accent,
            theme.tag_custom,
        ];
        // The upper half: the lower bits of a product say little about the letters.
        let sum = name.bytes().fold(0x811c_9dc5_u32, |sum, b| {
            (sum ^ u32::from(b)).wrapping_mul(0x0100_0193)
        }) >> 16;
        let side = (theme.fonts.small.line_height * 1.35).round();
        let mut letters = theme.section_heading(&self.kit);
        letters.size = (side * 0.42).round();
        letters.line_height = side * 0.6;
        letters.tracking = 0.0;
        row()
            .w(side)
            .h(side)
            .center()
            .radius(side / 2.0)
            .fill(colors[sum as usize % colors.len()])
            .a11y_hidden()
            .child(text(initials(name)).font(letters).color(theme.bg))
    }

    /// A line with its mark, whose text wraps beside it.
    fn marked(&self, mark: El, words: impl Into<String>, color: Color) -> El {
        row()
            .w_full()
            .gap(9.0)
            .items_start()
            .child(mark)
            .child(self.small(words, color).grow(1.0).min_w(0.0).wrap())
    }
}

fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let letters: String = match words.as_slice() {
        [] => "?".to_string(),
        [one] => one.chars().take(2).collect(),
        [first, .., last] => first.chars().take(1).chain(last.chars().take(1)).collect(),
    };
    letters.to_uppercase()
}

/// The Overview over the whole width of the window.
pub(crate) fn render(s: &AppState, theme: &GuiTheme, kit: &Kit) -> El {
    let into = s.frame.overview_scroll.clone();
    let look = Look {
        theme: theme.clone(),
        kit: kit.clone(),
        syn: crate::syntax::syntax_theme(theme, kit),
    };
    let width = s.main_pane_width().unwrap_or(THREE_COLUMNS);
    let pane = col()
        .key(OVERVIEW_PANE_KEY)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(theme.bg)
        .child(
            kit.scroll_bar(
                col()
                    .key(OVERVIEW_SCROLL_KEY)
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .on_scroll_offset(move |pos| into.set(pos))
                    .child(page(s, width, &look)),
            ),
        );
    // Enter and Space belong to the button or link that has the keyboard. They go on with the
    // review only while the page itself has it.
    pane_region(pane, FocusPane::Diff, "Overview", s, theme).on_key(|st, event, tx: &mut Tx| {
        let press = event.key == Key::Enter || event.key == Key::Text(" ".into());
        let taken = press && event.mods == Mods::default() && !tx.key_on_focused();
        !taken && crate::handle_key(st, event, tx)
    })
}

fn page(s: &AppState, width: f32, look: &Look) -> El {
    let pad = if width >= TWO_COLUMNS { 32.0 } else { 16.0 };
    let inner = (width - 2.0 * pad).max(120.0);
    let page = s.overview_page();
    let kind = s.subject();
    col()
        .key("overview-page")
        .w_full()
        .px(pad)
        .pt(if width >= TWO_COLUMNS { 22.0 } else { 14.0 })
        .pb(40.0)
        .gap(18.0)
        .child(head(s, kind, &page, look))
        .children(notices(s, look))
        .child(resume(s, kind, &page, inner, look))
        .children(map(s, &page, inner, look))
        .children(questions(s, kind, look))
        .child(body(s, kind, &page, inner, look))
}

// ----- What this is -----------------------------------------------------------------------

fn head(s: &AppState, kind: SubjectKind, page: &OverviewPage, look: &Look) -> El {
    col()
        .key("overview-head")
        .w_full()
        .gap(6.0)
        .child(eyebrow(s, kind, look))
        .child(title(s, look))
        .child(facts_line(s, kind, page, look))
}

/// In words what the page is about, and how old what the host said is.
fn eyebrow(s: &AppState, kind: SubjectKind, look: &Look) -> El {
    let theme = &look.theme;
    let mark = match kind {
        SubjectKind::PullRequest => &PULL_REQUEST_ICON,
        SubjectKind::Branch => &BRANCH_ICON,
        SubjectKind::Comparison => &COMPARE_ICON,
    };
    let mut line = row()
        .key("overview-kind")
        .w_full()
        .gaps(4.0, 7.0)
        .center_y()
        .flex_wrap()
        .child(look.mark_icon(mark, theme.ink_secondary))
        .child(
            text(kind.words())
                .key("overview-kind-words")
                .font(look.small_semibold())
                .color(theme.ink_secondary),
        )
        .child(el().grow(1.0));
    if s.is_syncing_external() {
        return line.child(crate::activity_ui::indicator(
            "pr-sync-activity",
            &glintdiff_core::activity::Activity::syncing_context(),
            0,
            theme,
            &look.kit,
        ));
    }
    if let Some(pr) = &s.external.pull_request {
        line = line.child(
            look.muted(format!(
                "Read from {} {}",
                pr.host_name(),
                s.clock.ago(pr.fetched_at)
            ))
            .key("overview-read-at")
            .help(s.clock.full(pr.fetched_at)),
        );
    }
    // Where the page says what is missing, the button to ask again stands beside that.
    if host_note(s, kind).is_some_and(|note| note.ask.is_some()) {
        return line;
    }
    line.child(sync_button("Sync", Weight::Quiet, look))
}

fn sync_button(label: &str, weight: Weight, look: &Look) -> El {
    look.button("btn-sync-external", label, weight)
        .help("Read the pull request and the issues again (S)")
        .on_press(AppState::sync_external)
}

fn host_note(s: &AppState, kind: SubjectKind) -> Option<overview::HostNote> {
    overview::host_note(
        kind,
        s.external.pull_request.as_ref(),
        &s.host_state(),
        s.overview_facts(),
        &s.clock,
    )
}

fn title(s: &AppState, look: &Look) -> El {
    let theme = &look.theme;
    let line = row()
        .key("overview-title")
        .w_full()
        .gaps(2.0, 10.0)
        .items_baseline()
        .flex_wrap();
    if let Some(pr) = &s.external.pull_request {
        return line
            .child(
                linked_text(s, &overview::host_line(&pr.title), theme)
                    .key("pr-title")
                    .wrap()
                    .min_w(0.0)
                    .shrink()
                    .font(look.title())
                    .color(theme.ink),
            )
            .child(
                quiet_link(format!("#{}", pr.number), Some(&pr.url))
                    .key("pr-link")
                    .help(format!("Open it on {}", pr.host_name()))
                    .font(TextStyle {
                        weight: 400.0,
                        ..look.title()
                    })
                    .color(theme.muted),
            );
    }
    let Some(ws) = &s.workspace else {
        return line;
    };
    let (words, font) = match PullRequestKey::from_target(&ws.target) {
        Some(key) => (format!("Pull request #{}", key.number()), look.title()),
        None => (
            review_title(&ws.context, None).to_string(),
            look.mono_title(),
        ),
    };
    line.child(
        text(words)
            .key("overview-name")
            .wrap_anywhere()
            .min_w(0.0)
            .shrink()
            .font(font)
            .color(theme.ink),
    )
}

fn state_color(pr: &PullRequestInfo, theme: &GuiTheme) -> Color {
    match pr.state.to_ascii_lowercase().as_str() {
        "open" => theme.good,
        "merged" => theme.tag_question,
        "closed" => theme.crit,
        _ => theme.muted,
    }
}

fn facts_line(s: &AppState, kind: SubjectKind, page: &OverviewPage, look: &Look) -> El {
    let theme = &look.theme;
    let mut line = row()
        .key("overview-facts")
        .w_full()
        .gaps(6.0, 14.0)
        .center_y()
        .flex_wrap();
    let Some(ws) = &s.workspace else {
        return line;
    };
    let ctx = &ws.context;
    let group = || row().gap(7.0).center_y().min_w(0.0).shrink();
    if let Some(pr) = &s.external.pull_request {
        line = line.child(
            look.state_chip(
                &PULL_REQUEST_ICON,
                overview::state_word(pr),
                state_color(pr, theme),
            )
            .key("pr-state"),
        );
        if let Some(author) = &page.author {
            line = line.child(
                group()
                    .key("pr-author")
                    .child(look.avatar(author))
                    .child(look.small(author.clone(), theme.ink)),
            );
        }
        line = line.child(
            group()
                .key("pr-branches")
                .child(look.name_chip(&overview::host_line(&pr.head_ref)))
                .child(look.muted("into"))
                .child(look.name_chip(&overview::host_line(&pr.base_ref))),
        );
    } else {
        if let Some(folder) = ctx
            .workdir
            .file_name()
            .filter(|_| kind == SubjectKind::Branch)
        {
            line = line.child(
                group()
                    .child(look.muted("worktree"))
                    .child(look.name_chip(&folder.to_string_lossy())),
            );
        }
        let commits = overview::commits_text(ctx);
        let base = look.name_chip(&ctx.base_ref);
        line = if kind == SubjectKind::Comparison {
            line.child(
                group()
                    .key("overview-ahead")
                    .child(look.muted("compared with"))
                    .child(base),
            )
            .child(look.small(commits, theme.ink_secondary))
        } else {
            line.child(
                group()
                    .key("overview-ahead")
                    .child(look.small(format!("{commits} ahead of"), theme.ink_secondary))
                    .child(base),
            )
        };
    }
    let host = s
        .external
        .pull_request
        .as_ref()
        .and_then(|pr| Some((pr.facts().additions?.into(), pr.facts().deletions?.into())));
    // The part that is shown can be smaller than what the host counts.
    if let Some((more, less)) = host.or(page.size) {
        line = line.child(
            row()
                .key("overview-size")
                .gap(6.0)
                .child(look.mono_small(format!("+{more}"), theme.add_sign))
                .child(look.mono_small(format!("−{less}"), theme.del_sign)),
        );
    }
    let uncommitted = s.overview_facts().map_or(0, |f| f.uncommitted_total);
    if uncommitted > 0 {
        line = line.child(
            look.small(
                format!("{} uncommitted", count(uncommitted, "file", "files")),
                theme.warn,
            )
            .key("overview-uncommitted-count"),
        );
    }
    if s.overview_facts().is_some_and(|f| f.uncommitted_unknown) {
        line = line.child(
            look.small("uncommitted files not known", theme.warn)
                .key("overview-uncommitted-count")
                .help(overview::UNCOMMITTED_UNKNOWN),
        );
    }
    let times = s.external.pull_request.as_ref();
    line.children(
        times
            .and_then(|pr| overview::times_text(pr, &s.clock))
            .map(|times| look.muted(times).key("pr-times")),
    )
}

// ----- What the reader has to know first --------------------------------------------------

/// A line across the page about something that changes how the rest is read.
fn notice(key: &'static str, tone: Tone, words: String, action: Option<El>, look: &Look) -> El {
    let theme = &look.theme;
    let color = match tone {
        Tone::Bad => theme.crit,
        Tone::Waiting => theme.warn,
        _ => theme.info,
    };
    row()
        .key(key)
        .w_full()
        .px(12.0)
        .py(8.0)
        .gaps(6.0, 12.0)
        .center_y()
        .flex_wrap()
        .radius(6.0)
        .fill(color.alpha(0.1))
        .border(1.0, color.alpha(0.45))
        .child(
            look.marked(look.mark(tone), words, theme.ink)
                .grow(1.0)
                .flex_basis(280.0)
                .min_w(0.0),
        )
        .children(action)
}

fn notices(s: &AppState, look: &Look) -> Vec<El> {
    let mut lines = Vec::new();
    let kind = s.subject();
    if let Some(note) = host_note(s, kind).filter(|note| note.tone != Tone::Neutral) {
        let ask = note
            .ask
            .filter(|_| !s.is_syncing_external())
            .map(|ask| sync_button(ask, Weight::Plain, look));
        lines.push(notice(
            "overview-host-note",
            note.tone,
            note.text,
            ask,
            look,
        ));
    }
    if let Some(behind) = s
        .overview_facts()
        .and_then(|facts| facts.behind_upstream.as_ref())
        .filter(|behind| behind.already_there > 0)
    {
        let upstream = behind.upstream.clone();
        // Compared with the branch it was merged into there is nothing left to see, unless
        // something is not committed.
        let uncommitted = s
            .overview_facts()
            .is_some_and(|f| f.uncommitted_total > 0 || f.uncommitted_unknown);
        let useful = behind.counts_others() || uncommitted;
        let action = look
            .button(
                "overview-compare-upstream",
                &format!("Compare with {upstream}"),
                Weight::Plain,
            )
            .on_press(move |st: &mut AppState| st.compare_with_base(&upstream));
        lines.push(notice(
            "overview-behind",
            match behind.counts_others() {
                true => Tone::Waiting,
                false => Tone::Neutral,
            },
            behind.sentence(),
            useful.then_some(action),
            look,
        ));
    }
    let scope = s
        .workspace
        .as_ref()
        .and_then(|ws| review_scope::scope_note(&ws.target, &ws.context, &s.summary));
    if let Some(scope) = scope {
        let all = look
            .button("overview-show-all", "Show all changes", Weight::Plain)
            .on_press(AppState::show_all_changes);
        lines.push(notice(
            "overview-scope",
            Tone::Neutral,
            scope,
            Some(all),
            look,
        ));
    }
    lines
}

// ----- How far the review is, and what comes next -----------------------------------------

fn resume(s: &AppState, kind: SubjectKind, page: &OverviewPage, width: f32, look: &Look) -> El {
    let theme = &look.theme;
    let progress = s.progress_text();
    let mut said = col().key("overview-progress").w_full().gap(4.0);
    let mut spans = Vec::new();
    let mut words = progress.counted.clone();
    if let Some(news) = &progress.news {
        words.push(' ');
        let from = words.len();
        words.push_str(news);
        spans.push(
            rune::Span::new(from, words.len())
                .weight(600.0)
                .color(theme.ink),
        );
    }
    said = said.child(
        text(words)
            .key("overview-progress-text")
            .spans(spans)
            .wrap()
            .font(theme.ui(&look.kit))
            .color(theme.ink_secondary),
    );
    if let Some(note) = host_note(s, kind).filter(|note| note.tone == Tone::Neutral) {
        said = said.child(look.muted(note.text).key("overview-host-note").wrap());
        if let Some(ask) = note.ask.filter(|_| !s.is_syncing_external()) {
            said = said.child(row().child(sync_button(ask, Weight::Quiet, look)));
        }
    }

    let next = page.next.and_then(|(at, reason)| {
        let entry = s.entries.get(at)?;
        Some((entry.stat.path.as_str(), reason))
    });
    let label = overview::continue_label(next, &s.summary);
    let go_on = look
        .button("overview-continue", &label, Weight::Main)
        .help(match next {
            Some((path, _)) => format!("Open {path} (Enter)"),
            None => "Show the changed files (Enter)".to_string(),
        })
        .child(
            text("↵")
                .font(theme.ui(&look.kit))
                .color(theme.on_accent)
                .a11y_hidden(),
        )
        .on_press(|st: &mut AppState, tx: &mut Tx| st.continue_review(tx));
    let less = s.narrower().map(|part| {
        let (key, label) = match part {
            Narrower::New => ("overview-only-new", "Show only what is new"),
            Narrower::Uncommitted => ("overview-only-uncommitted", "Only uncommitted"),
        };
        look.button(key, label, Weight::Plain)
            .on_press(move |st: &mut AppState| st.show_narrower(part))
    });
    let buttons = row()
        .gap(10.0)
        .center_y()
        .flex_wrap()
        .children(less)
        .children((!s.entries.is_empty()).then_some(go_on));
    if width < 620.0 {
        return col()
            .key("overview-resume")
            .w_full()
            .gap(12.0)
            .child(said)
            .child(buttons);
    }
    row()
        .key("overview-resume")
        .w_full()
        .gap(28.0)
        .items_start()
        .child(col().w(0.0).grow(1.0).min_w(0.0).child(said))
        .child(buttons)
}

// ----- The files as a map -----------------------------------------------------------------

/// The key of the card of the file at `path`.
pub fn map_card_key(path: &str) -> String {
    format!("overview-file-{path}")
}

fn map(s: &AppState, page: &OverviewPage, width: f32, look: &Look) -> Option<El> {
    if page.groups.is_empty() {
        return None;
    }
    let sizes: Vec<usize> = page
        .groups
        .iter()
        .map(|group| group.files.len() + usize::from(group.left_out > 0))
        .collect();
    let mut lines = col().key("overview-map").w_full().gap(12.0);
    // The cards get wider with the text in them.
    let scale = look.theme.text_width(1.0);
    for (at, line) in map_lines(&sizes, width / scale).into_iter().enumerate() {
        let mut drawn = row()
            .key(format!("overview-map-line-{at}"))
            .w_full()
            .gap(line.group_gap * scale)
            .items_end();
        for piece in line.pieces {
            let group = &page.groups[piece.group];
            let mut part = col().gap(6.0);
            if piece.cards.start == 0 {
                part = part.child(group_title(group, look));
            }
            let mut cards = row().gap(line.card_gap * scale);
            for card in piece.cards {
                cards = cards.child(match group.files.get(card) {
                    Some(&at) => file_card(s, at, line.card * scale, look),
                    None => rest_card(group, line.card * scale, look),
                });
            }
            drawn = drawn.child(part.child(cards));
        }
        lines = lines.child(drawn);
    }
    Some(lines)
}

fn group_title(group: &MapGroup, look: &Look) -> El {
    let again = group.bucket == glintdiff_core::classify::TriageBucket::StaleOrFlagged;
    let name = text(crate::changes_ui::bucket_title(group.bucket))
        .font(look.small_semibold())
        .color(if again {
            look.theme.warn
        } else {
            look.theme.muted
        });
    row()
        .gap(6.0)
        .center_y()
        .child(look.theme.group_mark(group.bucket))
        .child(name)
}

/// How a file stands, in a few words, with the colour of its card.
fn file_state(entry: &ReviewedFileEntry, theme: &GuiTheme) -> (String, Option<Color>) {
    match entry.status {
        _ if entry.shown_reviewed => ("Reviewed as shown".to_string(), Some(theme.good)),
        DerivedStatus::Reviewed => ("Reviewed".to_string(), Some(theme.good)),
        DerivedStatus::Stale => ("Changed since".to_string(), Some(theme.warn)),
        DerivedStatus::Flagged => ("Flagged".to_string(), Some(theme.warn)),
        DerivedStatus::Question => ("Question".to_string(), Some(theme.warn)),
        _ if entry.marked_hunks > 0 => (
            format!("{} reviewed", count(entry.marked_hunks, "hunk", "hunks")),
            None,
        ),
        _ => (change_size(&entry.stat), None),
    }
}

fn change_size(stat: &FileChangeStat) -> String {
    if stat.is_submodule() {
        return "Submodule".to_string();
    }
    if !stat.has_counts() {
        return "…".to_string();
    }
    glintdiff_core::preview::in_place_of_counts(stat)
        .unwrap_or_else(|| format!("+{} −{}", stat.additions, stat.deletions))
}

fn file_card(s: &AppState, at: usize, width: f32, look: &Look) -> El {
    let theme = &look.theme;
    let Some(entry) = s.entries.get(at) else {
        return el().w(width);
    };
    let path = entry.stat.path.clone();
    let name = path.rsplit('/').next().unwrap_or(&path).to_string();
    let (state, color) = file_state(entry, theme);
    let comments = entry.open_comments + entry.addressed_comments;
    let mut spoken = format!("{path}, {state}");
    if comments > 0 {
        spoken.push_str(&format!(", {}", count(comments, "comment", "comments")));
    }
    let mut below = row().w_full().gap(6.0).center_y().child(
        look.small(state, theme.ink_secondary)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );
    if comments > 0 {
        below = below.child(el().w(7.0).h(7.0).radius(3.5).fill(theme.overview_comment));
    }
    let open = path.clone();
    let card = col()
        .key(map_card_key(&path))
        .role("button")
        .label(spoken)
        .help(crate::tooltips::wrappable(&path))
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .w(width)
        .px(10.0)
        .py(8.0)
        .gap(1.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .hover_border(theme.accent)
        .on_press(move |st: &mut AppState, tx: &mut Tx| st.review_file(&open, tx))
        .child(
            text(name)
                .truncate()
                .min_w(0.0)
                .w_full()
                .font(look.small_semibold())
                .color(theme.ink),
        )
        .child(below);
    match color {
        Some(color) => card.fill(color.alpha(0.13)).border(1.0, color.alpha(0.5)),
        None => card.fill(theme.panel).border(1.0, theme.border),
    }
}

/// The card for the files of a group that have none of their own.
fn rest_card(group: &MapGroup, width: f32, look: &Look) -> El {
    let theme = &look.theme;
    let files = format!("{} more", group.left_out);
    let state = format!("{} reviewed", group.left_out_reviewed);
    col()
        .key(format!("overview-rest-{:?}", group.bucket))
        .role("button")
        .label(format!(
            "{files} in {}, {state}. Show all files",
            crate::changes_ui::bucket_title(group.bucket)
        ))
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .w(width)
        .px(10.0)
        .py(8.0)
        .gap(1.0)
        .radius(6.0)
        .border(1.0, theme.border_subtle)
        .hover_border(theme.accent)
        .cursor(Cursor::Pointer)
        .on_press(|st: &mut AppState, tx: &mut Tx| st.show_changes(tx))
        .child(text(files).font(look.small_semibold()).color(theme.accent))
        .child(look.muted(state))
}

// ----- Questions for the assistant --------------------------------------------------------

fn questions(s: &AppState, kind: SubjectKind, look: &Look) -> Option<El> {
    if !s.offers_questions() || s.entries.is_empty() {
        return None;
    }
    let theme = &look.theme;
    let news = s.progress_text().news.is_some();
    let mut line = row()
        .key("overview-questions")
        .w_full()
        .gaps(6.0, 8.0)
        .center_y()
        .flex_wrap()
        .child(look.mark_icon(&SPARK, theme.tag_question));
    for question in overview::questions(kind, &s.external, news) {
        let prompt = question.prompt;
        line = line.child(
            row()
                .key(format!("overview-ask-{}", question.key))
                .role("button")
                .label(format!("Ask the assistant: {}", question.label))
                .focusable(true)
                .keyboard_focus_only()
                .press_on_return()
                .px(11.0)
                .py(4.0)
                .radius(20.0)
                .border(1.0, theme.border)
                .hover(theme.hover)
                .cursor(Cursor::Pointer)
                .on_press(move |st: &mut AppState| st.ask_about_review(&prompt))
                .child(look.small(question.label, theme.ink_secondary)),
        );
    }
    Some(
        line.child(
            look.button("overview-ask-else", "Ask something else", Weight::Quiet)
                .on_press(AppState::ask_something_else),
        ),
    )
}

// ----- Below the map ----------------------------------------------------------------------

fn columns() -> El {
    row().w_full().gap(COLUMN_GAP).items_start().pt(10.0)
}

fn column(share: f32) -> El {
    col().w(0.0).grow(share).min_w(0.0).gap(SECTION_GAP)
}

fn body(s: &AppState, kind: SubjectKind, page: &Rc<OverviewPage>, width: f32, look: &Look) -> El {
    // The page's own padding is left out of `width`; the limits are of the page.
    let across = width + 64.0;
    let pr = s.external.pull_request.is_some();
    let aside = |beside: bool| {
        let parts = aside(s, kind, page, look);
        if beside {
            return col()
                .key("overview-aside")
                .w(ASIDE_WIDTH)
                .gap(SECTION_GAP)
                .children(parts);
        }
        if width < 520.0 {
            return col()
                .key("overview-aside")
                .w_full()
                .gap(SECTION_GAP)
                .children(parts);
        }
        // Two columns of short lines take half the height.
        let mut sides = [Vec::new(), Vec::new()];
        for (at, part) in parts.into_iter().enumerate() {
            sides[at % 2].push(part);
        }
        let mut both = row()
            .key("overview-aside")
            .w_full()
            .gap(COLUMN_GAP)
            .items_start();
        for side in sides {
            both = both.child(column(1.0).children(side));
        }
        both
    };
    let texts = |s: &AppState, cut: bool| -> Vec<El> {
        let mut parts = Vec::new();
        parts.extend(description(s, cut, look));
        parts.extend(uncommitted(s, look));
        // The commits of a pull request are its branch's own business; those of a branch or
        // a comparison are what it consists of.
        parts.extend((!pr).then(|| commits(s, look)).flatten());
        parts
    };
    let threads = |chars: usize| -> Vec<El> {
        [
            open_threads(s, page, chars, look),
            own_comments(s, chars, look),
        ]
        .into_iter()
        .flatten()
        .collect()
    };
    let small = look.theme.mono_small(&look.kit).size;
    let talk = || conversation(s, page, look);

    if across < TWO_COLUMNS {
        return col()
            .key("overview-body")
            .w_full()
            .gap(SECTION_GAP)
            .pt(10.0)
            .child(aside(false))
            .children(texts(s, true))
            .children(threads(path_chars(width - 180.0, small)))
            .children(talk());
    }
    let beside = width - ASIDE_WIDTH - COLUMN_GAP;
    if across < THREE_COLUMNS {
        return columns()
            .key("overview-body")
            .child(
                column(1.0)
                    .children(texts(s, true))
                    .children(threads(path_chars(beside - 180.0, small)))
                    .children(talk()),
            )
            .child(aside(true));
    }
    if across < FOUR_COLUMNS || !pr {
        let share = (beside - COLUMN_GAP) / 2.0;
        return columns()
            .key("overview-body")
            .child(column(1.0).children(texts(s, false)))
            .child(
                column(1.0)
                    .children(threads(path_chars(share - 180.0, small)))
                    .children(talk()),
            )
            .child(aside(true));
    }
    let share = (beside - 2.0 * COLUMN_GAP) / 3.0;
    columns()
        .key("overview-body")
        .child(column(1.0).children(texts(s, false)))
        .child(column(1.0).children(threads(path_chars(share - 180.0, small))))
        .child(column(1.0).children(talk()))
        .child(aside(true))
}

/// The description. `cut` where more comes below it.
fn description(s: &AppState, cut: bool, look: &Look) -> Option<El> {
    let pr = s.external.pull_request.as_ref()?;
    let theme = &look.theme;
    let font = theme.ui(&look.kit);
    let section = col()
        .key("overview-description")
        .w_full()
        .min_w(0.0)
        .gap(8.0);
    let long = cut && pr.body.len() > LONG_DESCRIPTION;
    let whole = !long || s.overview.shows(More::Description);
    let Some(text) = description_ui::render(s, !whole, font, theme, &look.kit, &look.syn) else {
        return Some(section.child(look.muted("This pull request has no description.")));
    };
    // One element whether it is whole or cut, so that nothing in it is another one then.
    let shown = col()
        .key("overview-description-text")
        .w_full()
        .min_w(0.0)
        .child(text);
    if !long {
        return Some(section.child(shown));
    }
    let shown = if whole {
        shown
    } else {
        shown.max_h(CUT_DESCRIPTION_HEIGHT).clip_y()
    };
    Some(section.child(shown).child(row().child(more_button(
        "overview-description-more",
        if whole {
            "Show less"
        } else {
            "Show the whole description"
        },
        More::Description,
        look,
    ))))
}

fn more_button(key: &'static str, label: &str, more: More, look: &Look) -> El {
    look.button(key, label, Weight::Quiet)
        .on_press(move |st: &mut AppState| st.overview.toggle(more))
}

fn uncommitted(s: &AppState, look: &Look) -> Option<El> {
    let facts = s.overview_facts()?;
    let theme = &look.theme;
    let mut list = look.section("overview-uncommitted", "Uncommitted");
    if facts.uncommitted_unknown {
        return Some(list.child(look.small(overview::UNCOMMITTED_UNKNOWN, theme.warn).wrap()));
    }
    if facts.uncommitted_total == 0 {
        return None;
    }
    let mut rows = col().w_full().gap(2.0);
    for (at, stat) in facts.uncommitted.iter().take(LIST_SHOWN).enumerate() {
        let path = stat.path.clone();
        rows = rows.child(
            row()
                .key(format!("overview-uncommitted-{at}"))
                .role("button")
                .help(crate::tooltips::wrappable(&format!("Open {path}")))
                .focusable(true)
                .keyboard_focus_only()
                .press_on_return()
                .w_full()
                .py(4.0)
                .gap(10.0)
                .center_y()
                .radius(4.0)
                .hover(theme.hover)
                .cursor(Cursor::Pointer)
                .child(look.mono_small(stat.kind.badge(), theme.muted))
                .child(
                    look.mono_small(path.clone(), theme.ink)
                        .truncate_head()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .children(crate::submodule_ui::change_labels(stat, theme, &look.kit))
                .on_press(move |st: &mut AppState, tx: &mut Tx| st.review_file(&path, tx)),
        );
    }
    list = list.child(rows);
    let more = facts.uncommitted_total.saturating_sub(LIST_SHOWN);
    Some(list.children(
        (more > 0).then(|| look.muted(format!("and {}", count(more, "more file", "more files")))),
    ))
}

fn commits(s: &AppState, look: &Look) -> Option<El> {
    let ctx = &s.workspace.as_ref()?.context;
    let theme = &look.theme;
    let list = look.section("overview-commits", "Commits");
    if ctx.commits.is_empty() {
        return Some(
            list.child(look.muted(format!("No commits that {} does not have.", ctx.base_ref))),
        );
    }
    let mut rows = col().w_full().gap(2.0);
    for commit in ctx.commits.iter().take(LIST_SHOWN) {
        let oid = commit.oid.clone();
        let at = chrono_at(commit.timestamp);
        rows = rows.child(
            row()
                .key(format!("overview-commit-{}", commit.short_oid))
                .role("button")
                .help(format!("Open commit {}", commit.short_oid))
                .focusable(true)
                .keyboard_focus_only()
                .press_on_return()
                .w_full()
                .py(4.0)
                .gap(12.0)
                .center_y()
                .radius(4.0)
                .hover(theme.hover)
                .cursor(Cursor::Pointer)
                .on_press(move |st: &mut AppState| st.show_commit_of_review(oid.clone()))
                .child(
                    look.small(commit.summary.clone(), theme.ink)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(look.mono_small(commit.short_oid.clone(), theme.muted))
                .children(at.map(|at| look.muted(s.clock.short(at)).help(s.clock.full(at)))),
        );
    }
    let all = (ctx.commits.len() > LIST_SHOWN).then(|| {
        row().child(
            look.button(
                "overview-all-commits",
                &overview::all_commits_label(ctx),
                Weight::Quiet,
            )
            .on_press(|st: &mut AppState| st.show_commits()),
        )
    });
    Some(list.child(rows).children(all))
}

fn chrono_at(seconds: i64) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::from_timestamp(seconds, 0)
}

// ----- What people said -------------------------------------------------------------------

/// A list whose rows are built when they are in view.
fn long_list(
    key: &'static str,
    count: usize,
    row_key: impl Fn(&AppState, usize) -> String + 'static,
    build: impl Fn(&AppState, usize) -> Option<El> + 'static,
) -> El {
    col()
        .key(key)
        .w_full()
        .growth(crate::views::rows_land_at_once())
        .virtual_rows(
            count,
            CARD_ESTIMATE,
            move |st: &AppState, at| Cow::Owned(row_key(st, at)),
            move |st: &AppState, at| match build(st, at) {
                Some(card) => col().w_full().pb(8.0).child(card),
                None => el(),
            },
        )
}

fn thread_at(s: &AppState, at: usize) -> Option<&PrReviewThread> {
    s.external.pull_request.as_ref()?.threads.get(at)
}

fn open_threads(s: &AppState, page: &Rc<OverviewPage>, chars: usize, look: &Look) -> Option<El> {
    let all = page.open_threads.len() + page.resolved_threads.len();
    if all == 0 {
        return None;
    }
    let resolved = s.overview.shows(More::ResolvedThreads);
    let open = page.open_threads.len();
    // Which of them are resolved is not always said: then none is called open.
    let unknown = s
        .external
        .pull_request
        .as_ref()
        .is_some_and(|pr| pr.discussion.resolved_unknown);
    let mut list = look.section(
        "overview-threads",
        match open {
            0 => "Threads".to_string(),
            n if unknown => format!("Threads ({n})"),
            n => format!("Open threads ({n})"),
        },
    );
    if let Some(said) = page.threads.as_ref().filter(|_| open == 0 || unknown) {
        list = list.child(
            look.muted(format!("{}.", said.text))
                .key("overview-threads-said")
                .wrap(),
        );
    }
    let every = s.overview.shows(More::OpenThreads);
    let first = if every { open } else { first_of(open) };
    let shown = first
        + if resolved {
            page.resolved_threads.len()
        } else {
            0
        };
    if shown > 0 {
        let place = move |page: &OverviewPage, row: usize| match row.checked_sub(first) {
            None => page.open_threads.get(row).copied(),
            Some(row) => page.resolved_threads.get(row).copied(),
        };
        let (keys, rows, look) = (page.clone(), page.clone(), look.clone());
        list = list.child(long_list(
            "overview-thread-list",
            shown,
            move |_, row| format!("pr-thread-{}", place(&keys, row).unwrap_or(usize::MAX)),
            move |st, row| {
                let at = place(&rows, row)?;
                Some(thread_card(st, at, thread_at(st, at)?, chars, &look))
            },
        ));
    }
    let list = list.children((first_of(open) < open).then(|| {
        let label = match every {
            true if unknown => "Show fewer threads".to_string(),
            true => "Show fewer open threads".to_string(),
            false if unknown => format!("Show all {open} threads"),
            false => format!("Show all {open} open threads"),
        };
        row().child(more_button(
            "overview-threads-all",
            &label,
            More::OpenThreads,
            look,
        ))
    }));
    let hidden = page.resolved_threads.len();
    Some(list.children((hidden > 0).then(|| {
        row().child(more_button(
            "overview-threads-more",
            &match (resolved, hidden) {
                (true, _) => "Hide resolved threads".to_string(),
                (false, 1) => "Show 1 resolved thread".to_string(),
                (false, n) => format!("Show {n} resolved threads"),
            },
            More::ResolvedThreads,
            look,
        ))
    })))
}

/// How many of `total` cards show at first. One more is not worth a button.
fn first_of(total: usize) -> usize {
    if total > CARDS_SHOWN + 1 {
        CARDS_SHOWN
    } else {
        total
    }
}

/// A card that opens its place: by a press beside its links and its text, and with the
/// keyboard on it by `Enter`.
fn card(
    key: String,
    name: String,
    open: impl Fn(&mut AppState, &mut Tx) + 'static,
    look: &Look,
) -> El {
    col()
        .key(key)
        .role("button")
        .label(name)
        .on_background_press(move |st: &mut AppState, tx: &mut Tx| {
            if st.acts_on_drawn_repository() {
                open(st, tx);
            }
        })
        // After the press, which takes the card out of the Tab order.
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .w_full()
        .px(12.0)
        .py(9.0)
        .gap(4.0)
        .radius(6.0)
        .fill(look.theme.panel)
        .border(1.0, look.theme.border_subtle)
        .hover_border(look.theme.accent)
        .cursor(Cursor::Pointer)
}

fn thread_card(s: &AppState, at: usize, thread: &PrReviewThread, chars: usize, look: &Look) -> El {
    let theme = &look.theme;
    let first = thread.comments.first();
    let author = overview::host_line(first.map_or("", |c| c.author.as_str()));
    let replies = (thread.total_comments.unwrap_or(0) as usize)
        .max(thread.comments.len())
        .saturating_sub(1);
    let id = thread.id.clone();
    let place = overview::host_line(&review_threads::location_label(thread));
    let name = format!("Thread by {author} on {place}");
    let mut head = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(look.avatar(&author))
        .child(
            text(author)
                .truncate()
                .min_w(0.0)
                .font(look.small_semibold())
                .color(theme.ink),
        )
        .child(
            look.mono_small(
                overview::host_line(&review_threads::location_label_within(thread, chars)),
                theme.accent,
            )
            .truncate()
            .grow(1.0)
            .min_w(0.0)
            .help(crate::tooltips::wrappable(&place)),
        );
    if thread.is_resolved {
        head = head.child(look.small("resolved", theme.good));
    } else if thread.is_outdated {
        head = head.child(look.small("outdated", theme.warn));
    }
    head = head.child(look.muted(match replies {
        0 => "no reply".to_string(),
        n => count(n, "reply", "replies"),
    }));
    let mut card = card(
        format!("pr-thread-{at}"),
        name,
        move |st, tx| {
            st.jump_to_pr_thread(&id, Some(tx));
        },
        look,
    )
    .child(head);
    if let Some(first) = first {
        card = card.child(render_comment_body(
            s,
            &first.body,
            "pr-thread-body",
            theme.small(&look.kit),
            theme,
            &look.kit,
            &look.syn,
        ));
    }
    // Where the thread has got to: its last reply, as one line.
    if let Some(last) = thread.comments.get(1..).and_then(<[_]>::last) {
        card = card.child(
            look.muted(format!(
                "↳ {}: {}",
                overview::host_line(&last.author),
                card_line(&last.body, 160)
            ))
            .key("pr-thread-last")
            .truncate()
            .min_w(0.0),
        );
    }
    card
}

fn own_comments(s: &AppState, chars: usize, look: &Look) -> Option<El> {
    let listed = Rc::new(s.unsettled_comments());
    let settled = s.all_comments.len() - listed.len();
    if s.all_comments.is_empty() && s.external.pull_request.is_some() {
        return None;
    }
    let mut list = look.section(
        "overview-comments",
        match listed.len() {
            0 => "Your comments".to_string(),
            n => format!("Your comments ({n})"),
        },
    );
    if s.all_comments.is_empty() {
        return Some(
            list.child(
                look.muted("None yet. Press c on a line of a change to write one.")
                    .wrap(),
            ),
        );
    }
    let every = s.overview.shows(More::Comments);
    let all = listed.len();
    let first = if every { all } else { first_of(all) };
    let (keys, rows, own) = (listed.clone(), listed.clone(), look.clone());
    if !listed.is_empty() {
        list = list.child(long_list(
            "overview-comment-list",
            first,
            move |st, row| {
                let id = keys.get(row).and_then(|&at| st.all_comments.get(at));
                format!("overview-comment-{}", id.map_or(-1, |c| c.id))
            },
            move |st, row| {
                let comment = st.all_comments.get(*rows.get(row)?)?;
                Some(comment_card(st, comment, chars, &own))
            },
        ));
    }
    let list = list.children((first_of(all) < all).then(|| {
        let label = match every {
            true => "Show fewer".to_string(),
            false => format!("Show all {all} comments"),
        };
        row().child(more_button(
            "overview-comments-all",
            &label,
            More::Comments,
            look,
        ))
    }));
    Some(list.children((settled > 0).then(|| {
        look.muted(format!(
            "{} resolved",
            count(settled, "more is", "more are")
        ))
    })))
}

fn comment_card(s: &AppState, comment: &ReviewComment, chars: usize, look: &Look) -> El {
    let theme = &look.theme;
    let id = comment.id;
    let color = theme.tag_color(&comment.label);
    let side = theme.fonts.small.line_height * 0.9;
    let mut head = row()
        .w_full()
        .gap(7.0)
        .center_y()
        .child(crate::views::tag_icon(
            s.comment_labels.icon(&comment.label),
            color,
            side,
        ))
        .child(
            text(display_name(&comment.label).to_string())
                .font(look.small_semibold())
                .color(color),
        )
        .child(
            look.mono_small(
                comment_location::location_label_within(comment, chars),
                theme.muted,
            )
            .truncate()
            .grow(1.0)
            .min_w(0.0)
            .help(crate::tooltips::wrappable(
                &comment_location::location_label(comment),
            )),
        );
    if comment.state == CommentState::Addressed {
        head = head.child(look.small("addressed", theme.info));
    }
    if comment.github_comment_id.is_some() {
        head = head.child(look.muted("sent"));
    }
    if !comment.replies.is_empty() {
        head = head.child(look.muted(count(comment.replies.len(), "reply", "replies")));
    }
    let name = format!(
        "Your {} on {}",
        match comment.label.as_str() {
            "comment" => "comment".to_string(),
            label => format!("comment ({})", display_name(label)),
        },
        comment_location::location_label(comment)
    );
    card(
        format!("overview-comment-{id}"),
        name,
        move |st, tx| {
            st.jump_to_comment(id, Some(tx));
        },
        look,
    )
    .child(head)
    .child(render_comment_body(
        s,
        &comment.body,
        "overview-comment-body",
        theme.small(&look.kit),
        theme,
        &look.kit,
        &look.syn,
    ))
}

fn entry_of(s: &AppState, said: Said) -> Option<DiscussionEntry<'_>> {
    let talk = &s.external.pull_request.as_ref()?.discussion;
    match said {
        Said::Review(at) => talk.reviews.get(at).map(DiscussionEntry::Review),
        Said::Comment(at) => talk.conversation.get(at).map(DiscussionEntry::Comment),
    }
}

fn conversation(s: &AppState, page: &Rc<OverviewPage>, look: &Look) -> Option<El> {
    let pr = s.external.pull_request.as_ref()?;
    let theme = &look.theme;
    // What the discussion could not bring this time: a cap, or a part the host did not
    // answer for.
    let notes: Vec<El> = pr
        .discussion
        .discussion_notes()
        .into_iter()
        .enumerate()
        .map(|(at, note)| {
            look.small(note, theme.warn)
                .key(format!("pr-discussion-note-{at}"))
                .wrap()
        })
        .collect();
    if page.talk.is_empty() && notes.is_empty() {
        return None;
    }
    let list = look
        .section("overview-conversation", "Conversation")
        .children(notes);
    if page.talk.is_empty() {
        return Some(list);
    }
    let (rows, look) = (page.clone(), look.clone());
    Some(list.child(long_list(
        "overview-talk",
        page.talk.len(),
        |_, at| format!("pr-discussion-{at}"),
        move |st, at| Some(said_row(st, at, entry_of(st, *rows.talk.get(at)?)?, &look)),
    )))
}

fn said_row(s: &AppState, at: usize, entry: DiscussionEntry<'_>, look: &Look) -> El {
    let theme = &look.theme;
    let color = match entry {
        DiscussionEntry::Review(review) => match review.state {
            ReviewState::ChangesRequested => theme.warn,
            ReviewState::Approved => theme.good,
            _ => theme.muted,
        },
        DiscussionEntry::Comment(_) => theme.muted,
    };
    let author = overview::host_line(entry.author());
    let head = row()
        .w_full()
        .gaps(2.0, 6.0)
        .center_y()
        .flex_wrap()
        .child(
            text(author.clone())
                .font(look.small_semibold())
                .color(theme.ink),
        )
        .child(look.small(entry.phrase(), color))
        .child({
            let url = entry.url().filter(|url| is_http_url(url));
            let when = s.clock.full(entry.at());
            quiet_link(s.clock.ago(entry.at()), url)
                .key(format!("pr-discussion-open-{at}"))
                .help(match url {
                    Some(_) => format!("{when}. Open it at its host"),
                    None => when,
                })
                .font(theme.small(&look.kit))
                .color(theme.muted)
        });
    let mut said = col()
        .w(0.0)
        .grow(1.0)
        .min_w(0.0)
        .pt(2.0)
        .gap(3.0)
        .child(head);
    if !entry.body().trim().is_empty() {
        said = said.child(render_comment_body(
            s,
            entry.body(),
            "pr-discussion-body",
            theme.small(&look.kit),
            theme,
            &look.kit,
            &look.syn,
        ));
    }
    row()
        .key(format!("pr-discussion-{at}"))
        .w_full()
        .gap(10.0)
        .pb(6.0)
        .items_start()
        .child(look.avatar(&author))
        .child(said)
}

// ----- The facts --------------------------------------------------------------------------

fn aside(s: &AppState, kind: SubjectKind, page: &OverviewPage, look: &Look) -> Vec<El> {
    [
        merge(page, look),
        checks(s, page, look),
        reviewers(page, look),
        Some(issues(s, page, look)),
        worktree(s, kind, look),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn merge(page: &OverviewPage, look: &Look) -> Option<El> {
    if page.merge.is_empty() {
        return None;
    }
    let mut lines = col().w_full().gap(8.0);
    for (at, line) in page.merge.iter().enumerate() {
        let color = match line.tone {
            Tone::Neutral | Tone::Unknown => look.theme.ink_secondary,
            _ => look.theme.ink,
        };
        lines = lines.child(
            look.marked(look.mark(line.tone), line.text.clone(), color)
                .key(format!("overview-merge-{at}")),
        );
    }
    Some(
        look.section("overview-merge", "Ready to merge?")
            .child(lines),
    )
}

fn checks(s: &AppState, page: &OverviewPage, look: &Look) -> Option<El> {
    let pr = s.external.pull_request.as_ref()?;
    let theme = &look.theme;
    let list = look.section("overview-checks", "Checks");
    let list = list.children(
        overview::checks_note(pr, &s.clock)
            .map(|note| look.muted(note).key("overview-checks-note").wrap()),
    );
    if page.checks.is_empty() {
        return Some(list);
    }
    // Those that failed or still run come first and always show.
    let pressing = page
        .checks
        .iter()
        .filter(|c| matches!(c.outcome, CheckOutcome::Failed | CheckOutcome::Pending))
        .count();
    let all = s.overview.shows(More::Checks);
    let total = page.checks.len();
    let first = CHECKS_SHOWN.max(pressing.min(3 * CHECKS_SHOWN));
    let mut rows = col().w_full().gap(8.0);
    for (at, check) in page.checks.iter().enumerate() {
        if at >= first && !all {
            break;
        }
        let (mark, color) = match check.outcome {
            CheckOutcome::Passed => (&CHECK, theme.good),
            CheckOutcome::Failed => (&CROSS, theme.crit),
            CheckOutcome::Pending => (&RUNNING, theme.warn),
            CheckOutcome::Neutral => (&DASH, theme.muted),
        };
        rows = rows.child(
            row()
                .key(format!("pr-check-{at}"))
                .w_full()
                .gap(9.0)
                .center_y()
                .child(look.mark_icon(mark, color))
                .child(
                    quiet_link(check.name.clone(), check.url.as_deref())
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0)
                        .help(match &check.url {
                            Some(_) => format!("{}: open it on {}", check.name, pr.host_name()),
                            None => check.name.clone(),
                        })
                        .font(theme.small(&look.kit))
                        .color(theme.ink),
                )
                .child(look.small(
                    check.detail.clone(),
                    match check.outcome {
                        CheckOutcome::Failed => theme.crit,
                        _ => theme.muted,
                    },
                )),
        );
    }
    Some(list.child(rows).children((total > first).then(|| {
        row().child(more_button(
            "overview-checks-more",
            &if all {
                "Show fewer".to_string()
            } else {
                format!("Show all {total} checks")
            },
            More::Checks,
            look,
        ))
    })))
}

fn reviewers(page: &OverviewPage, look: &Look) -> Option<El> {
    if page.reviewers.is_empty() {
        return None;
    }
    let theme = &look.theme;
    let mut rows = col().w_full().gap(8.0);
    for (at, reviewer) in page.reviewers.iter().enumerate() {
        rows = rows.child(
            row()
                .key(format!("overview-reviewer-{at}"))
                .w_full()
                .gaps(2.0, 9.0)
                .center_y()
                .child(look.avatar(&reviewer.name))
                .child(
                    look.small(reviewer.name.clone(), theme.ink)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(look.small(
                    reviewer.said,
                    match reviewer.tone {
                        Tone::Good => theme.good,
                        Tone::Bad | Tone::Waiting => theme.warn,
                        _ => theme.muted,
                    },
                )),
        );
    }
    Some(look.section("overview-reviewers", "Reviewers").child(rows))
}

fn issues(s: &AppState, page: &OverviewPage, look: &Look) -> El {
    let details: Vec<IssueRow<'_>> = s.external.issue_rows();
    let mut list = look.section(
        "overview-issues",
        if page.issues.len() == 1 {
            "Issue"
        } else {
            "Issues"
        },
    );
    let cleared = s.external.issue_pin == IssuePin::Cleared;
    if cleared || !page.issues.iter().any(|issue| issue.primary) {
        list = list.child(
            look.muted(overview::no_issue_text(&s.external))
                .key("issue-none")
                .wrap(),
        );
    }
    if cleared {
        list = list.child(row().child(pin_button(
            "btn-issue-auto".to_string(),
            "Look for it again",
            IssuePin::Auto,
            look,
        )));
    }
    let row_of = |line: &IssueLine| details.iter().find(|row| row.key == line.key);
    let mut at = 0;
    for line in &page.issues {
        list = list.child(issue_item(s, at, line, row_of(line), look));
        at += 1;
    }
    let folded = page.commit_references.len();
    if folded > 0 {
        let open = s.overview.shows(More::CommitReferences);
        list = list.child(
            row().child(
                more_button(
                    "overview-commit-references",
                    &format!(
                        "{} {}",
                        if open { "▾" } else { "▸" },
                        overview::commit_references_text(folded)
                    ),
                    More::CommitReferences,
                    look,
                )
                .shrink()
                .label(overview::commit_references_text(folded))
                .expanded(open),
            ),
        );
        if open {
            for line in &page.commit_references {
                list = list.child(issue_item(s, at, line, row_of(line), look));
                at += 1;
            }
        }
    }
    list
}

fn pin_button(key: String, label: &str, pin: IssuePin, look: &Look) -> El {
    look.button(key, label, Weight::Quiet)
        .on_press(move |st: &mut AppState| st.set_issue_pin(pin.clone()))
}

fn issue_item(
    s: &AppState,
    at: usize,
    line: &IssueLine,
    known: Option<&IssueRow<'_>>,
    look: &Look,
) -> El {
    let theme = &look.theme;
    let details = known.and_then(|row| row.details);
    let mut head = row()
        .w_full()
        .gaps(2.0, 8.0)
        .items_baseline()
        .flex_wrap()
        .child(
            link_label(line.key.clone(), line.url.as_deref(), theme)
                .key(format!("issue-link-{at}"))
                .font(look.small_semibold())
                .color(theme.accent),
        );
    if let Some(details) = details {
        head = head.child(look.muted(match details.kind_badge() {
            Some(kind) => overview::host_line(&format!("{kind}, {}", details.state.label())),
            None => overview::host_line(details.state.label()),
        }));
    }
    let mut item = col()
        .key(format!("issue-card-{at}"))
        .w_full()
        .gap(3.0)
        .child(head);
    if let Some(details) = details {
        item = item.child(
            linked_text(s, &overview::host_line(&details.title), theme)
                .wrap()
                .font(theme.small(&look.kit))
                .color(theme.ink),
        );
    }
    if let Some(failure) = s.issue_failure(&line.key) {
        item = item.child(
            look.small(overview::host_line(&failure.message), theme.warn)
                .key(format!("issue-failure-{at}"))
                .wrap(),
        );
    }
    item = item.child(
        look.muted(line.origin.clone())
            .key(format!("issue-origin-{at}"))
            .wrap(),
    );

    let mut actions = row().gaps(2.0, 12.0).flex_wrap();
    let body = details.and_then(|details| {
        details
            .acceptance_criteria_md
            .as_deref()
            .or(Some(details.description_md.as_str()))
            .filter(|body| !body.trim().is_empty())
    });
    let more = body.is_some() || details.is_some_and(|d| !d.linked_docs.is_empty());
    let open = s.overview.issue_open.as_deref() == Some(line.key.as_str());
    if more {
        let key = line.key.clone();
        actions = actions.child(
            look.button(
                format!("issue-more-{at}"),
                if open { "Hide details" } else { "Details" },
                Weight::Quiet,
            )
            .expanded(open)
            .on_press(move |st: &mut AppState| {
                let shown = &mut st.overview.issue_open;
                *shown = (shown.as_ref() != Some(&key)).then(|| key.clone());
            }),
        );
    }
    actions = actions.child(if line.pinned {
        pin_button(format!("issue-pin-{at}"), "Unpin", IssuePin::Auto, look)
    } else if line.primary {
        pin_button(
            format!("issue-pin-{at}"),
            "Pin",
            IssuePin::Pinned(line.key.clone()),
            look,
        )
        .help("Keep this issue also when another one is named")
    } else {
        pin_button(
            format!("issue-pin-{at}"),
            "Make it the issue",
            IssuePin::Pinned(line.key.clone()),
            look,
        )
    });
    if line.primary {
        actions = actions.child(pin_button(
            "btn-issue-clear".to_string(),
            "Not this issue",
            IssuePin::Cleared,
            look,
        ));
    }
    item = item.child(actions);
    if let (true, Some(details)) = (open, details) {
        if let Some(body) = body {
            item = item.child(
                linked_text(s, &overview::host_lines(body), theme)
                    .key(format!("issue-{at}-text"))
                    .wrap()
                    .font(theme.small(&look.kit))
                    .color(theme.ink_secondary),
            );
        }
        for (d, doc) in details.linked_docs.iter().enumerate() {
            item = item.child(
                col()
                    .key(format!("issue-{at}-doc-{d}"))
                    .w_full()
                    .gap(2.0)
                    .child(
                        link_label(
                            format!("Spec: {}", overview::host_line(&doc.title)),
                            Some(&doc.url),
                            theme,
                        )
                        .wrap()
                        .font(theme.small(&look.kit))
                        .color(theme.accent),
                    )
                    .children(
                        doc.excerpt_md
                            .as_deref()
                            .map(|words| look.muted(overview::host_lines(words)).wrap()),
                    ),
            );
        }
    }
    item
}

/// Where the files are, what they are compared with, and the way into an editor.
fn worktree(s: &AppState, kind: SubjectKind, look: &Look) -> Option<El> {
    let ws = s.workspace.as_ref()?;
    let checked_out = ws.target.is_checked_out();
    if !checked_out && kind == SubjectKind::PullRequest {
        return None;
    }
    let theme = &look.theme;
    let ctx = &ws.context;
    let line = |label: &str, value: El| {
        row()
            .w_full()
            .gap(10.0)
            .items_start()
            .child(look.muted(label.to_string()).w(theme.text_width(52.0)))
            .child(col().w(0.0).grow(1.0).min_w(0.0).gap(3.0).child(value))
    };
    let mut rows = col().w_full().gap(8.0);
    if checked_out {
        let folder = glintdiff_core::about::shorten_home(&ctx.workdir, s.config_paths.home());
        rows = rows.child(
            line("Folder", look.mono_small(folder, theme.ink).wrap_anywhere())
                .key("overview-folder"),
        );
    }
    let mut base = col().w_full().gap(3.0).child(
        look.mono_small(ctx.base_ref.clone(), theme.ink)
            .key("overview-base")
            .wrap_anywhere(),
    );
    let facts = s.overview_facts();
    // Where commits that are in the upstream already are counted, the page's top says so.
    if let Some(behind) = facts
        .and_then(|facts| facts.behind_upstream.as_ref())
        .filter(|behind| behind.already_there == 0)
    {
        let upstream = behind.upstream.clone();
        base = base.child(look.muted(behind.sentence()).wrap()).child(
            row().child(
                look.button(
                    "overview-compare-upstream",
                    &format!("Compare with {upstream}"),
                    Weight::Quiet,
                )
                .on_press(move |st: &mut AppState| st.compare_with_base(&upstream)),
            ),
        );
    }
    if checked_out && facts.is_some_and(|facts| facts.base_chosen) {
        base = base.child(
            row().child(
                look.button(
                    "overview-default-base",
                    "Use the default base",
                    Weight::Quiet,
                )
                .on_press(AppState::forget_base),
            ),
        );
    }
    rows = rows.child(line("Base", base));
    if checked_out {
        rows = rows.child(line(
            "Editor",
            row().child(
                look.button("overview-open-editor", "Open in your editor", Weight::Quiet)
                    .shrink()
                    .help("Open the folder in the editor chosen in Settings")
                    .on_press(AppState::open_working_tree_in_editor),
            ),
        ));
    } else {
        rows = rows.child(line(
            "Files",
            look.muted("Read from the commits. Nothing is checked out.")
                .wrap(),
        ));
    }
    Some(
        look.section(
            "overview-worktree",
            if checked_out { "Worktree" } else { "Compared" },
        )
        .child(rows),
    )
}

/// What the window's bottom line says while the Overview shows.
pub(crate) fn status_hints(s: &AppState) -> &'static str {
    if s.external.pull_request.is_some() {
        "Enter continue · j/k scroll · S sync · P finish review · ⌘L switch to · ⌘K palette · r reload"
    } else if s.subject() == SubjectKind::PullRequest {
        "Enter continue · j/k scroll · S read the pull request · P hand off · ⌘L switch to · ⌘K palette · r reload"
    } else {
        "Enter continue · j/k scroll · S sync · P hand off · ⌘L switch to · ⌘K palette · r reload"
    }
}
