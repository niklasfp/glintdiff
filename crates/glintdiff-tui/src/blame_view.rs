//! Repo View's blame gutter in the terminal: the `B` toggle, the range a scroll widens, the
//! bars and commit blocks beside the source lines, the strip under the pane, and the actions
//! that open a blamed commit or peel back to its parent.
//!
//! What is blamed and how the working tree is overlaid comes from `glintdiff_core::blame`;
//! this module only decides what the terminal asks for and draws.

use std::ops::RangeInclusive;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use glintdiff_core::blame::{
    BLAME_MARGIN, BlameFile, BlameRequest, BlameRun, MAX_BLAME_LINES, strip_text, viewport_range,
};

use crate::state::{AppModel, Effect, MainViewMode, WorkspaceView};
use crate::theme::TuiTheme;

/// Blame gutter state: whether it shows, the lines it holds, the run on its way and the
/// range that run asks for.
#[derive(Debug, Default)]
pub struct BlamePane {
    /// `B`: the reader wants the gutter beside the source.
    pub shown: bool,
    pub file: Option<BlameFile>,
    pub seq: u64,
    pub run: Option<BlameRun>,
    pub loading: bool,
    /// The range the newest request asks for.
    pub requested: Option<RangeInclusive<u32>>,
    pub error: Option<String>,
    /// "Blame read." was said since the gutter was turned on: a widening answer is quiet.
    pub announced: bool,
    /// The path and commit the gutter is for.
    pub path: Option<String>,
    pub rev: Option<String>,
}

impl BlamePane {
    /// Forgets the lines of the file that was shown, keeping the reader's wish to see the
    /// gutter and the one blame thread. An answer still on its way is dropped by `seq`.
    pub fn forget_lines(&mut self) {
        self.ready();
    }

    /// Forgets the lines, the error and the range asked for: what a new file needs. The run
    /// stays, and so does whether an answer is on its way.
    pub fn ready(&mut self) {
        self.file = None;
        self.error = None;
        self.requested = None;
        self.path = None;
        self.rev = None;
    }
}

/// Messages the blame gutter sends.
#[derive(Clone, Debug)]
pub enum BlameMsg {
    /// `B`.
    Toggle,
    /// `gb`, `Enter` or a press on the gutter: open the cursor line's commit in the inspector.
    OpenCommit,
    /// `gp`: blame the parent of the cursor line's commit at the path it had there.
    Parent,
    /// The answer of a run, with the sequence number it carried.
    Loaded {
        seq: u64,
        result: std::result::Result<BlameFile, String>,
    },
    /// The `File Info` tab's blame row: show the gutter.
    FromFileInfo,
}

/// Whether the gutter can show here: Repo View's Source view of a text file.
pub fn available(model: &AppModel) -> bool {
    model.view() == WorkspaceView::Repo
        && model.main_view_mode == MainViewMode::Source
        && model
            .source_view
            .as_ref()
            .is_some_and(|source| !source.blob.is_binary && !source.blob.truncated)
}

/// Why the gutter cannot show here, in the words both apps use when it is asked for.
pub fn unavailable_message(model: &AppModel) -> &'static str {
    if model.main_view_mode != MainViewMode::Source {
        "Blame shows in the Source view: press O to read the file."
    } else {
        "Blame is not available for a binary file or one over the load limit."
    }
}

/// The line the cursor of the main pane is on.
fn cursor_line(model: &AppModel) -> u32 {
    model.current_cursor_line().1.unwrap_or(1).max(1)
}

/// Handles one blame message.
pub fn update(model: &mut AppModel, msg: BlameMsg) -> Vec<Effect> {
    let mut effects = Vec::new();
    match msg {
        // The gutter is Repo View's: in Review View these keys change nothing, so that view
        // behaves as it always has.
        BlameMsg::Toggle => {
            if model.view() == WorkspaceView::Repo {
                toggle(model, &mut effects);
            }
        }
        BlameMsg::FromFileInfo => {
            if model.view() == WorkspaceView::Repo && !model.blame.shown {
                toggle(model, &mut effects);
            }
        }
        BlameMsg::OpenCommit => {
            if model.view() == WorkspaceView::Repo {
                open_commit(model, &mut effects);
            }
        }
        BlameMsg::Parent => {
            if model.view() == WorkspaceView::Repo {
                parent(model, &mut effects);
            }
        }
        BlameMsg::Loaded { seq, result } => loaded(model, seq, result, &mut effects),
    }
    effects
}

fn toggle(model: &mut AppModel, effects: &mut Vec<Effect>) {
    if model.blame.shown {
        model.blame.shown = false;
        // An answer still on its way belongs to a gutter that is no longer shown.
        model.blame.seq += 1;
        model.blame.loading = false;
        model.blame.forget_lines();
        model.status_message = Some("Blame gutter hidden.".to_string());
        return;
    }
    if !available(model) {
        model.blame.shown = false;
        model.status_message = Some(unavailable_message(model).to_string());
        return;
    }
    model.blame.shown = true;
    model.blame.announced = false;
    model.blame.forget_lines();
    request(model, effects, cursor_line(model));
    if model.blame.error.is_none() && model.blame.loading {
        model.status_message = Some("Reading the blame…".to_string());
    }
}

/// The range a reader at `line` needs, or `None` while the lines it would see are already
/// there. A range that would grow past [`MAX_BLAME_LINES`] slides around `line` instead of
/// keeping its start.
fn wanted_range(current: Option<&RangeInclusive<u32>>, line: u32) -> Option<RangeInclusive<u32>> {
    let near_edge = BLAME_MARGIN / 4;
    match current {
        Some(range) if line > *range.start() + near_edge && line + near_edge < *range.end() => None,
        Some(range) => {
            let start = (*range.start()).min(*viewport_range(line).start()).max(1);
            let end = (*range.end()).max(*viewport_range(line).end());
            let width = end.saturating_sub(start).saturating_add(1);
            let range = if width > MAX_BLAME_LINES {
                viewport_range(line)
            } else if start == *range.start() && end == *range.end() {
                return None;
            } else {
                start..=end
            };
            Some(range)
        }
        None => Some(viewport_range(line)),
    }
}

/// Asks for the lines around `line`, taking over from a run that is on its way.
fn request(model: &mut AppModel, effects: &mut Vec<Effect>, line: u32) {
    let Some(source) = &model.source_view else {
        return;
    };
    let path = source.path.clone();
    let rev = model.source_rev.clone();
    if model.blame.path.as_deref() != Some(path.as_str()) || model.blame.rev != rev {
        model.blame.ready();
        model.blame.path = Some(path.clone());
        model.blame.rev = rev.clone();
    }
    let wanted = wanted_range(model.blame.requested.as_ref(), line);
    let Some(range) = wanted else {
        return;
    };
    // A newer request takes over from the one on its way: the thread keeps the newest only.
    model.blame.seq += 1;
    model.blame.loading = true;
    model.blame.requested = Some(range.clone());
    effects.push(Effect::RequestBlame {
        seq: model.blame.seq,
        request: BlameRequest { path, rev, range },
        context: Box::new(model.context.clone()),
        target: model.target.clone(),
    });
}

fn loaded(
    model: &mut AppModel,
    seq: u64,
    result: std::result::Result<BlameFile, String>,
    _effects: &mut Vec<Effect>,
) {
    if seq != model.blame.seq {
        // A request another one overtook: its answer changes nothing.
        return;
    }
    model.blame.loading = false;
    match result {
        Ok(file) => {
            let same_file = model
                .source_view
                .as_ref()
                .is_some_and(|source| source.path == file.path)
                && model.blame.rev == model.source_rev;
            if !same_file {
                // The reader left the file the answer is for.
                return;
            }
            model.blame.error = None;
            model.blame.file = Some(file);
            if !model.blame.announced {
                model.blame.announced = true;
                model.status_message = Some("Blame read.".to_string());
            }
        }
        Err(message) => {
            model.blame.file = None;
            model.blame.error = Some(message.clone());
            model.status_message = Some(message);
            // The thread's answer ended it: the next request starts a new one.
            model.blame.run = None;
        }
    }
}

/// Answers a running blame whose request another one has not replaced, and reports whether
/// anything changed. Called from the runtime's loop.
pub fn poll(model: &mut AppModel) -> Option<BlameMsg> {
    let answer = model.blame.run.as_ref()?.poll()?;
    Some(BlameMsg::Loaded {
        seq: answer.seq,
        result: answer.result.map_err(|error| error.to_string()),
    })
}

/// Asks for a wider range when the cursor has moved to the edge of the lines the gutter
/// holds. Called after every message.
pub fn after_update(model: &mut AppModel) -> Vec<Effect> {
    let mut effects = Vec::new();
    if !model.blame.shown || !available(model) {
        return effects;
    }
    let line = cursor_line(model);
    let covered = model
        .blame
        .file
        .as_ref()
        .is_some_and(|file| file.covers(line));
    let near_edge = model.blame.file.as_ref().is_none_or(|file| {
        file.partial && line + BLAME_MARGIN / 4 >= file.last_line()
            || (file.first_line > 1 && line <= file.first_line + BLAME_MARGIN / 4)
    });
    if !covered || near_edge {
        request(model, &mut effects, line);
    }
    effects
}

/// A new source file (or another version of it) is in the pane: its lines are not the ones
/// the gutter held.
pub fn after_source_loaded(model: &mut AppModel) -> Vec<Effect> {
    let mut effects = Vec::new();
    model.blame.ready();
    if model.blame.shown && available(model) {
        request(model, &mut effects, cursor_line(model));
    } else {
        // Nothing new will be asked for: an answer for the old lines must not land.
        model.blame.seq += 1;
        model.blame.loading = false;
    }
    effects
}

/// Reads the blame now, for a headless render.
pub fn load_sync(model: &mut AppModel, workspace: &glintdiff_core::ReviewWorkspace) {
    load_sync_at(model, workspace, chrono::Utc::now().timestamp());
}

/// Reads the blame against the clock `now`, for a test or a scene whose ages must not change
/// between runs.
pub fn load_sync_at(model: &mut AppModel, workspace: &glintdiff_core::ReviewWorkspace, now: i64) {
    if !model.blame.shown || !available(model) {
        return;
    }
    let Some(source) = &model.source_view else {
        return;
    };
    let request = BlameRequest {
        path: source.path.clone(),
        rev: model.source_rev.clone(),
        range: viewport_range(cursor_line(model)),
    };
    model.blame.path = Some(request.path.clone());
    model.blame.rev = request.rev.clone();
    match glintdiff_core::blame::blame_file(
        &workspace.git,
        &workspace.context,
        &workspace.target,
        &request,
        now,
    ) {
        Ok(file) => {
            model.blame.file = Some(file);
            model.blame.error = None;
            model.blame.loading = false;
        }
        Err(error) => {
            model.blame.file = None;
            model.blame.error = Some(error.to_string());
            model.blame.loading = false;
        }
    }
}

/// `gb`, `Enter` or a press on the gutter: the cursor line's commit in the inspector.
fn open_commit(model: &mut AppModel, effects: &mut Vec<Effect>) {
    let line = cursor_line(model);
    let Some(commit) = model
        .blame
        .file
        .as_ref()
        .and_then(|file| file.at(line))
        .and_then(|blamed| blamed.commit.as_ref())
    else {
        model.status_message = Some(
            "No commit to open here: the line is not committed yet or its blame is not read."
                .to_string(),
        );
        return;
    };
    model.history.inspector_seq += 1;
    effects.push(Effect::RequestCommitDetail {
        seq: model.history.inspector_seq,
        rev: commit.oid.clone(),
    });
    model.status_message = Some("Loading the commit…".to_string());
}

/// `gp`: blame the parent of the cursor line's commit at the path the file had there, and
/// remember where the reader was so `Ctrl-o` comes back.
fn parent(model: &mut AppModel, effects: &mut Vec<Effect>) {
    let line = cursor_line(model);
    let Some(target) = model
        .blame
        .file
        .as_ref()
        .and_then(|file| file.parent_target(line))
    else {
        model.status_message = Some(
            "No earlier version to blame: the line's commit is the first one for this file."
                .to_string(),
        );
        return;
    };
    if let Some(current) = model.current_jump_location() {
        model.jump_history.push(current);
    }
    model.focused_path = Some(target.path.clone());
    // The version is set when the answer is applied; the lines of the file being left stay
    // until then, and the answer's load site is the one that asks for a source.
    model.file_seq += 1;
    model.loading_file = true;
    model.pending_jump = Some((
        target.path.clone(),
        target.line,
        glintdiff_core::store::DiffSide::New,
        None,
    ));
    let effect = model.load_source_at_rev_effect(target.path, target.rev);
    effects.push(effect);
    model.status_message = Some("Blaming the parent commit.".to_string());
}

/// How many characters of a commit's details the gutter shows beside a pane of `width` cells.
/// A narrow pane shows the age bar only, and the strip under it still names the commit.
pub fn meta_width(width: usize) -> usize {
    if width >= 116 {
        28
    } else if width >= 70 {
        18
    } else {
        0
    }
}

/// The cells the blame gutter takes before the diff marks of a line, for a pane of `width`.
pub fn gutter_width(width: usize) -> usize {
    // The bar, the space after it, the details and the space after those.
    1 + 1 + meta_width(width) + usize::from(meta_width(width) > 0)
}

/// The blame cells at the start of a source line: the age bar and, where a run of one
/// commit begins, its short id, author and age. Every line reserves the same width, so the
/// code does not move as the reader scrolls.
pub fn line_spans(
    model: &AppModel,
    theme: &TuiTheme,
    line: u32,
    pane_width: usize,
) -> Vec<Span<'static>> {
    // While the lines are on their way the same column stays blank, so the code does not
    // move when they arrive.
    let Some(file) = &model.blame.file else {
        return vec![Span::raw(" ".repeat(gutter_width(pane_width)))];
    };
    let Some(blamed) = file.at(line) else {
        return vec![Span::raw(" ".repeat(gutter_width(pane_width)))];
    };
    let color = theme.blame_color(blamed.age(), blamed.uncommitted);
    let mut spans = vec![Span::styled(
        "▌",
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )];
    let meta = meta_width(pane_width);
    if meta > 0 {
        spans.push(Span::raw(" "));
        let text = if file.starts_run(line) {
            match &blamed.commit {
                Some(commit) if meta >= 22 => format!(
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
        spans.push(Span::styled(
            pad_to(&text, meta),
            if file.starts_run(line) {
                Style::default().fg(theme.muted)
            } else {
                Style::default()
            },
        ));
        spans.push(Span::raw(" "));
    }
    spans
}

/// `text` cut or padded to exactly `width` terminal cells.
fn pad_to(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let cells = ch.to_string().width();
        if used + cells > width {
            break;
        }
        out.push(ch);
        used += cells;
    }
    while used < width {
        out.push(' ');
        used += 1;
    }
    out
}

/// The strip under the pane naming the cursor line's commit, with its references linked.
/// `None` when the gutter is off or the line's blame is not read.
pub fn strip_line(model: &AppModel, width: usize) -> Option<Line<'static>> {
    let file = model.blame.file.as_ref()?;
    let line = cursor_line(model);
    let blamed = file.at(line)?;
    let text = if blamed.uncommitted {
        "Not committed yet in this file.".to_string()
    } else {
        strip_text(file, line)?
    };
    let text = cut_to(&text, width.saturating_sub(1));
    let mut spans = vec![Span::styled(
        " ",
        Style::default().fg(model.tui_theme.border),
    )];
    spans.extend(crate::links::linked_spans(
        model,
        &text,
        Style::default().fg(model.tui_theme.ink_secondary),
    ));
    Some(Line::from(spans))
}

fn cut_to(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let cells = ch.to_string().width();
        if used + cells > width {
            break;
        }
        out.push(ch);
        used += cells;
    }
    out
}

/// The commit a click on the blame gutter opens, as the row and line of the main pane.
pub fn commit_at(model: &AppModel, line: u32) -> Option<String> {
    let file = model.blame.file.as_ref()?;
    let blamed = file.at(line)?;
    if blamed.uncommitted {
        return None;
    }
    Some(blamed.commit.as_ref()?.oid.clone())
}
