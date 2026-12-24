//! The files of the review on the Overview, as the table of `glintdiff_core::overview::files`:
//! what is changed where, and how much of it is reviewed. A press on a row leads to its file in
//! the list of changed files.

use std::borrow::Cow;
use std::rc::Rc;

use glintdiff_core::ReviewedFileEntry;
use glintdiff_core::classify::TriageBucket;
use glintdiff_core::overview::count;
use glintdiff_core::overview::files::{
    FileTable, Folder, TableGroup, TableLine, TableRow, Tally, line_counts, spoken_lines,
};
use glintdiff_core::preview::in_place_of_counts;
use glintdiff_core::store::DerivedStatus;
use rune::{Color, Cursor, El, Tx, col, el, row, text};

use crate::AppState;
use crate::changes_ui::bucket_title;
use crate::overview_ui::{More, OverviewPage};
use crate::overview_view::Look;
use crate::theme::GuiTheme;
use crate::tooltips::wrappable;

pub(crate) const FILES_KEY: &str = "overview-files";

/// The key of the row of the file at `path`.
pub fn file_key(path: &str) -> String {
    format!("overview-file-{path}")
}

pub fn group_key(group: TriageBucket) -> String {
    format!("overview-group-{group:?}")
}

pub fn folder_key(group: TriageBucket, path: &str) -> String {
    format!("overview-folder-{group:?}-{path}")
}

pub fn more_key(group: TriageBucket) -> String {
    format!("overview-more-{group:?}")
}

const GAP: f32 = 12.0;
/// Between the mark of a group and its name.
const MARK_GAP: f32 = 8.0;
const LINES_GAP: f32 = 8.0;
/// The space between two halves of a table that names every file.
const HALVES_GAP: f32 = 40.0;
/// A table this wide that names every file stands in two halves.
const TWO_HALVES: f32 = 900.0;
const COUNT_WIDTH: f32 = 60.0;
const STATE_WIDTH: f32 = 108.0;
/// The least the names get before the bars go.
const NAME_WIDTH: f32 = 190.0;
const BAR_MIN: f32 = 60.0;
const BAR_MAX: f32 = 420.0;
/// The length of the bar of a change that is too small to have one.
const SLIVER: f32 = 3.0;
/// Above a group that has another one above it.
const GROUP_GAP: f32 = 4.0;
const ROW_PADDING: f32 = 1.5;

/// The widths of the columns, in points. The names take what is left.
#[derive(Clone, Copy)]
struct Columns {
    /// `None` where every file has a row.
    count: Option<f32>,
    lines: f32,
    /// `None` where there is no room for them.
    bar: Option<f32>,
    state: f32,
}

impl Columns {
    fn of(table: &FileTable, width: f32, look: &Look) -> Self {
        let theme = &look.theme;
        let count = (!table.names_all).then(|| theme.text_width(COUNT_WIDTH));
        // As wide as the longest number, so that a small review has room for its bars.
        let counts = table.groups.iter().filter_map(|g| g.tally.line_counts());
        let longest = counts.map(|(a, d)| a.chars().count().max(d.chars().count()));
        let chars = longest.max().unwrap_or(0).max(4) as f32;
        let lines = (chars * 0.62 * theme.mono_small(&look.kit).size).ceil();
        let state = theme.text_width(STATE_WIDTH);
        let fixed =
            count.map_or(0.0, |count| count + GAP) + 2.0 * lines + LINES_GAP + state + 3.0 * GAP;
        let names = theme.text_width(NAME_WIDTH);
        let bar = (0.5 * (width - fixed))
            .min(BAR_MAX)
            .min(width - fixed - names);
        Self {
            count,
            lines,
            bar: (bar >= BAR_MIN).then_some(bar),
            state,
        }
    }

    fn both_lines(&self) -> f32 {
        2.0 * self.lines + LINES_GAP
    }
}

pub(crate) fn table(s: &AppState, page: &Rc<OverviewPage>, width: f32, look: &Look) -> Option<El> {
    let table = &page.files;
    if table.groups.is_empty() {
        return None;
    }
    let lines = table.lines(|group| s.overview.shows(More::Files(group)));
    if table.names_all && width >= look.theme.text_width(TWO_HALVES) {
        let half = (width - HALVES_GAP) / 2.0;
        let (left, right) = lines.split_at(half_of(&lines));
        let side = |lines: &[TableLine]| part(page, lines.to_vec(), half, look).w(half);
        return Some(
            row()
                .key(FILES_KEY)
                .w_full()
                .gap(HALVES_GAP)
                .items_start()
                .child(side(left).key("overview-files-left"))
                .child(side(right).key("overview-files-right")),
        );
    }
    Some(part(page, lines, width, look).key(FILES_KEY).w_full())
}

/// Where a table is cut in two halves that are about as long: only above a group.
fn half_of(lines: &[TableLine]) -> usize {
    let starts = (1..lines.len()).filter(|&at| starts_group(lines[at]));
    starts
        .min_by_key(|&at| at.max(lines.len() - at))
        .unwrap_or(lines.len())
}

fn starts_group(line: TableLine) -> bool {
    matches!(line, TableLine::Group(_) | TableLine::Single(..))
}

/// Some lines of the table below each other. A folder more or a file more is a row more, so
/// only the ones in view are built.
fn part(page: &Rc<OverviewPage>, lines: Vec<TableLine>, width: f32, look: &Look) -> El {
    let columns = Columns::of(&page.files, width, look);
    let height = look.theme.small(&look.kit).line_px() + 2.0 * ROW_PADDING;
    let lines = Rc::new(lines);
    let (keys, of_keys) = (lines.clone(), page.clone());
    let (page, look) = (page.clone(), look.clone());
    col()
        .growth(crate::views::rows_land_at_once())
        .virtual_rows(
            lines.len(),
            height,
            move |s: &AppState, at| {
                Cow::Owned(
                    keys.get(at)
                        .map_or_else(String::new, |line| line_key(s, &of_keys.files, *line)),
                )
            },
            move |s: &AppState, at| {
                let line = lines.get(at).copied();
                let Some(shown) =
                    line.and_then(|line| line_el(s, &page.files, line, columns, &look))
                else {
                    return el();
                };
                let above = match line.is_some_and(starts_group) && at > 0 {
                    true => GROUP_GAP,
                    false => 0.0,
                };
                // The list gives the outermost element a key of its own.
                col().w_full().pt(above).child(shown)
            },
        )
}

fn line_key(s: &AppState, table: &FileTable, line: TableLine) -> String {
    match line {
        TableLine::Group(at) => format!("row-{}", group_key(table.groups[at].bucket)),
        TableLine::More(at) => format!("row-{}", more_key(table.groups[at].bucket)),
        TableLine::Single(_, at) => file_line_key(s, at),
        TableLine::Row(group, at) => match &table.groups[group].rows[at] {
            TableRow::File(at) => file_line_key(s, *at),
            TableRow::Folder(folder) => {
                format!(
                    "row-{}",
                    folder_key(table.groups[group].bucket, &folder.path)
                )
            }
        },
    }
}

fn file_line_key(s: &AppState, at: usize) -> String {
    match s.entries.get(at) {
        Some(entry) => format!("row-{}", file_key(&entry.stat.path)),
        None => format!("row-gone-{at}"),
    }
}

fn line_el(
    s: &AppState,
    table: &FileTable,
    line: TableLine,
    columns: Columns,
    look: &Look,
) -> Option<El> {
    match line {
        TableLine::Group(at) => group_row(s, table, &table.groups[at], columns, look),
        TableLine::More(at) => Some(more_row(s, table, &table.groups[at], columns, look)),
        TableLine::Single(group, at) => {
            let bucket = table.groups[group].bucket;
            file_row(table, bucket, true, s.entries.get(at)?, columns, look)
        }
        TableLine::Row(group, at) => {
            let bucket = table.groups[group].bucket;
            match &table.groups[group].rows[at] {
                TableRow::File(at) => {
                    file_row(table, bucket, false, s.entries.get(*at)?, columns, look)
                }
                TableRow::Folder(folder) => folder_row(s, table, bucket, folder, columns, look),
            }
        }
    }
}

/// What the columns of a row say.
struct Cells {
    name: El,
    files: Option<String>,
    lines: El,
    bar: Option<El>,
    state: El,
}

fn cells(cells: Cells, columns: Columns, look: &Look) -> El {
    let mut line = row()
        .w_full()
        .py(ROW_PADDING)
        .gap(GAP)
        .center_y()
        .child(cells.name.grow(1.0).min_w(0.0));
    if let Some(width) = columns.count {
        let files = cells.files.unwrap_or_default();
        line = line.child(
            row()
                .w(width)
                .justify_end()
                .child(look.small(files, look.theme.ink_secondary)),
        );
    }
    line = line.child(cells.lines);
    if let Some(width) = columns.bar {
        line = line.child(row().w(width).center_y().children(cells.bar));
    }
    line.child(cells.state.w(columns.state))
}

/// A row that is pressed.
fn pressable(line: El, key: String, spoken: String, look: &Look) -> El {
    line.key(key)
        .role("button")
        .label(spoken)
        .focusable(true)
        .keyboard_focus_only()
        .press_on_return()
        .radius(4.0)
        .hover(look.theme.hover)
        .cursor(Cursor::Pointer)
}

fn line_cells(counts: Option<(String, String)>, waits: bool, columns: Columns, look: &Look) -> El {
    let cell = |words: String, color: Color| {
        row()
            .w(columns.lines)
            .justify_end()
            .child(look.mono_small(words, color))
    };
    let theme = &look.theme;
    let (added, deleted) = match counts {
        Some(counts) => counts,
        None if waits => (String::new(), "…".to_string()),
        None => Default::default(),
    };
    let color = if waits { theme.muted } else { theme.del_sign };
    row()
        .gap(LINES_GAP)
        .child(cell(added, theme.add_sign))
        .child(cell(deleted, color))
}

/// How much of the review this is, and what of it is reviewed.
fn bar(table: &FileTable, tally: Bar, group: TriageBucket, width: f32, look: &Look) -> Option<El> {
    let long = (table.share(tally.lines)? * width).clamp(SLIVER, width);
    let height = match tally.heading {
        true => 9.0,
        false => 6.0,
    };
    Some(
        row()
            .key("bar")
            .w(long)
            .h(height)
            .clip_rounded(2.0)
            .fill(look.theme.group_color(group))
            .child(
                el().key("done")
                    .w(long * tally.done)
                    .h(height)
                    .fill(look.theme.good),
            )
            .a11y_hidden(),
    )
}

struct Bar {
    lines: u64,
    done: f32,
    heading: bool,
}

impl Bar {
    fn of(tally: &Tally, heading: bool) -> Self {
        Self {
            lines: tally.lines(),
            done: tally.done(),
            heading,
        }
    }
}

/// How many are reviewed, once one is.
fn reviewed_words(tally: &Tally, look: &Look) -> El {
    let theme = &look.theme;
    let words = match tally.reviewed {
        0 => return row(),
        n if n == tally.files => look.small("Reviewed", theme.good),
        n => look.small(format!("{n} reviewed"), theme.ink_secondary),
    };
    row().justify_end().child(words)
}

fn group_title(group: TriageBucket, look: &Look) -> El {
    let theme = &look.theme;
    let color = match group {
        TriageBucket::StaleOrFlagged => theme.warn,
        _ => theme.ink,
    };
    row()
        .gap(MARK_GAP)
        .min_w(0.0)
        .center_y()
        .child(theme.group_mark(group))
        .child(
            text(bucket_title(group))
                .truncate()
                .min_w(0.0)
                .font(look.small_semibold())
                .color(color),
        )
}

fn group_row(
    s: &AppState,
    table: &FileTable,
    group: &TableGroup,
    columns: Columns,
    look: &Look,
) -> Option<El> {
    let title = bucket_title(group.bucket);
    let name = group_title(group.bucket, look);
    let tally = &group.tally;
    let line = cells(
        Cells {
            name,
            files: Some(count(tally.files, "file", "files")),
            lines: line_cells(tally.line_counts(), tally.is_counting(), columns, look),
            bar: columns
                .bar
                .and_then(|width| bar(table, Bar::of(tally, true), group.bucket, width, look)),
            state: reviewed_words(tally, look),
        },
        columns,
        look,
    );
    let path = s.entries.get(group.opens)?.stat.path.clone();
    let line = pressable(
        line,
        group_key(group.bucket),
        format!("{title}, {}", tally.spoken()),
        look,
    )
    .on_press(move |st: &mut AppState, tx: &mut Tx| st.review_group(&path, tx));
    Some(line)
}

/// How far the names below a group are from the edge: below its name, beside its mark.
fn indented(name: El, look: &Look) -> El {
    let mark = 0.75 * look.theme.small(&look.kit).size;
    row().pl(mark + MARK_GAP).child(name)
}

fn folder_row(
    s: &AppState,
    table: &FileTable,
    group: TriageBucket,
    folder: &Folder,
    columns: Columns,
    look: &Look,
) -> Option<El> {
    let theme = &look.theme;
    let tally = &folder.tally;
    let name = look
        .small(folder.name.clone(), theme.ink_secondary)
        .truncate_head()
        .min_w(0.0)
        .grow(1.0);
    let line = cells(
        Cells {
            name: indented(name, look),
            files: Some(tally.files.to_string()),
            lines: line_cells(tally.line_counts(), tally.is_counting(), columns, look),
            bar: columns
                .bar
                .and_then(|width| bar(table, Bar::of(tally, false), group, width, look)),
            state: reviewed_words(tally, look),
        },
        columns,
        look,
    );
    let path = s.entries.get(folder.opens)?.stat.path.clone();
    let spoken = match folder.path.as_str() {
        "" => folder.name.clone(),
        path => path.to_string(),
    };
    Some(
        pressable(
            line,
            folder_key(group, &folder.path),
            format!("{spoken}, {}", tally.spoken()),
            look,
        )
        .help(wrappable(&spoken).into_owned())
        .on_press(move |st: &mut AppState, tx: &mut Tx| st.review_group(&path, tx)),
    )
}

/// The row that opens the rest of a group's rows, or closes them again.
fn more_row(
    s: &AppState,
    table: &FileTable,
    group: &TableGroup,
    columns: Columns,
    look: &Look,
) -> El {
    let theme = &look.theme;
    let open = s.overview.shows(More::Files(group.bucket));
    let rest = &group.rest;
    let label = match group.more_label() {
        Some(label) if !open => label,
        _ => group.fewer_label().to_string(),
    };
    let name = look
        .small(label.clone(), theme.accent)
        .truncate()
        .min_w(0.0);
    let line = cells(
        Cells {
            name: indented(name, look),
            files: (!open).then(|| rest.files.to_string()),
            lines: match open {
                true => line_cells(None, false, columns, look),
                false => line_cells(rest.line_counts(), rest.is_counting(), columns, look),
            },
            bar: columns
                .bar
                .filter(|_| !open)
                .and_then(|width| bar(table, Bar::of(rest, false), group.bucket, width, look)),
            state: match open {
                true => row(),
                false => reviewed_words(rest, look),
            },
        },
        columns,
        look,
    );
    let bucket = group.bucket;
    let title = bucket_title(bucket);
    let spoken = match open {
        true => format!("{label} of {title}"),
        false => format!("{label} of {title}, {}", rest.spoken()),
    };
    pressable(line, more_key(bucket), spoken, look)
        .expanded(open)
        .on_press(move |st: &mut AppState| st.overview.toggle(More::Files(bucket)))
}

/// How a file stands, in a few words. Empty while nothing was done with it.
fn file_state(entry: &ReviewedFileEntry, theme: &GuiTheme) -> Option<(String, Color)> {
    Some(match entry.status {
        _ if entry.shown_reviewed => ("Reviewed as shown".to_string(), theme.good),
        DerivedStatus::Reviewed => ("Reviewed".to_string(), theme.good),
        DerivedStatus::Stale => ("Changed since".to_string(), theme.warn),
        DerivedStatus::Flagged => ("Flagged".to_string(), theme.warn),
        DerivedStatus::Question => ("Question".to_string(), theme.warn),
        _ if entry.marked_hunks > 0 => (
            format!("{} done", count(entry.marked_hunks, "hunk", "hunks")),
            theme.ink_secondary,
        ),
        _ => return None,
    })
}

fn file_row(
    table: &FileTable,
    group: TriageBucket,
    single: bool,
    entry: &ReviewedFileEntry,
    columns: Columns,
    look: &Look,
) -> Option<El> {
    let theme = &look.theme;
    let stat = &entry.stat;
    let path = stat.path.clone();
    let state = file_state(entry, theme);
    let comments = entry.open_comments + entry.addressed_comments;

    let counts = stat.has_counts() && !stat.is_submodule();
    let said = match stat.is_submodule() {
        true => Some("Submodule".to_string()),
        false => in_place_of_counts(stat),
    };
    let lines = (counts && said.is_none())
        .then(|| line_counts(stat.additions as u64, stat.deletions as u64));
    let mut spoken = match single {
        true => format!("{}, {path}", bucket_title(group)),
        false => path.clone(),
    };
    match (&said, stat.has_counts()) {
        (Some(said), _) => spoken.push_str(&format!(", {said}")),
        (None, true) => spoken.push_str(&format!(
            ", {}",
            spoken_lines(stat.additions as u64, stat.deletions as u64)
        )),
        (None, false) => spoken.push_str(", lines still being counted"),
    }
    if let Some((state, _)) = &state {
        spoken.push_str(&format!(", {state}"));
    }
    if comments > 0 {
        spoken.push_str(&format!(", {}", count(comments, "comment", "comments")));
    }

    let done = f32::from(u8::from(entry.is_read()));
    let size = lines
        .as_ref()
        .map_or(0, |_| (stat.additions + stat.deletions) as u64);
    let lines = match said {
        Some(said) => row()
            .w(columns.both_lines())
            .justify_end()
            .child(look.muted(said)),
        None => line_cells(lines, !counts, columns, look),
    };
    let state = row()
        .gap(6.0)
        .center_y()
        .justify_end()
        .children((comments > 0).then(|| {
            el().key("comments")
                .w(7.0)
                .h(7.0)
                .radius(3.5)
                .fill(theme.overview_comment)
        }))
        .children(state.map(|(words, color)| look.small(words, color).truncate().min_w(0.0)));
    let name = crate::views::name_and_folder(&path, theme, &look.kit);
    let name = match single {
        true => row()
            .gap(GAP)
            .center_y()
            .child(group_title(group, look))
            .child(name),
        false => indented(name, look),
    };
    let line = cells(
        Cells {
            name,
            files: single.then(|| count(1, "file", "files")),
            lines,
            bar: columns.bar.and_then(|width| {
                let of_file = Bar {
                    lines: size,
                    done,
                    heading: single,
                };
                bar(table, of_file, group, width, look)
            }),
            state,
        },
        columns,
        look,
    );
    let open = path.clone();
    Some(
        pressable(line, file_key(&path), spoken, look)
            .help(wrappable(&path).into_owned())
            .on_press(move |st: &mut AppState, tx: &mut Tx| st.review_file(&open, tx)),
    )
}
