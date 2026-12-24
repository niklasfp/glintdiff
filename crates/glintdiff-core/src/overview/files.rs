//! The files of a review as a table: one row per group, and below it either the files of the
//! group by name or the folders they are in, the biggest change first. Which of the two is
//! decided once for the whole review, so that a table never mixes them; only what has to be
//! looked at again is by name in either.
//!
//! It is made when the change list or its counts arrive, never in a frame, and holds places in
//! the list, never copies of its rows.

use std::collections::HashMap;

use crate::ReviewedFileEntry;
use crate::classify::TriageBucket;
use crate::git::FileChangeStat;
use crate::image_diff::group_digits;
use crate::preview::in_place_of_counts;

/// A review of no more files than this names all of them.
pub const NAMED_FILES: usize = 12;
/// The folders a group shows before the rest is asked for.
const FOLDERS_SHOWN: usize = 4;
/// The part of the biggest group a group comes to before it shows its folders, as one in so
/// many: below that their rows would say little and take the room of what matters.
const FOLDERS_FROM: u64 = 20;
/// The files to look at again that show before the rest is asked for.
const AGAIN_SHOWN: usize = 8;

/// What some files come to together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub files: usize,
    pub reviewed: usize,
    pub additions: u64,
    pub deletions: u64,
    /// Changed lines of the files that are reviewed.
    reviewed_lines: u64,
    /// Files whose lines were not counted yet.
    pending: usize,
}

impl Tally {
    fn add(&mut self, entry: &ReviewedFileEntry) {
        self.files += 1;
        self.reviewed += usize::from(entry.is_read());
        self.pending += usize::from(!entry.stat.has_counts());
        if let Some((added, deleted)) = counted_lines(&entry.stat) {
            self.additions += added;
            self.deletions += deleted;
            if entry.is_read() {
                self.reviewed_lines += added + deleted;
            }
        }
    }

    fn join(&mut self, other: &Self) {
        self.files += other.files;
        self.reviewed += other.reviewed;
        self.additions += other.additions;
        self.deletions += other.deletions;
        self.reviewed_lines += other.reviewed_lines;
        self.pending += other.pending;
    }

    /// The lines that were added and removed.
    pub fn lines(&self) -> u64 {
        self.additions + self.deletions
    }

    /// Some of its lines are still being counted.
    pub fn is_counting(&self) -> bool {
        self.pending > 0
    }

    /// How much of it is reviewed, from 0 to 1: of its lines, or of its files where none of
    /// them has any.
    pub fn done(&self) -> f32 {
        let (part, whole) = match self.lines() {
            0 => (self.reviewed as u64, self.files as u64),
            lines => (self.reviewed_lines, lines),
        };
        match whole {
            0 => 0.0,
            whole => part as f32 / whole as f32,
        }
    }

    /// `+34,572` and `−14,093`. `None` where no file has lines, and while they are counted.
    pub fn line_counts(&self) -> Option<(String, String)> {
        (!self.is_counting() && self.lines() > 0)
            .then(|| line_counts(self.additions, self.deletions))
    }

    /// `140 files, 34,572 lines added, 14,093 removed, 12 reviewed`, to be read out.
    pub fn spoken(&self) -> String {
        let mut said = super::count(self.files, "file", "files");
        if self.is_counting() {
            said.push_str(", lines still being counted");
        } else if self.lines() > 0 {
            said.push_str(&format!(
                ", {}",
                spoken_lines(self.additions, self.deletions)
            ));
        }
        said.push_str(&format!(", {} reviewed", self.reviewed));
        said
    }
}

/// The lines of a file that was counted. A picture, a binary file, one that is too large to
/// count and a submodule have none.
fn counted_lines(stat: &FileChangeStat) -> Option<(u64, u64)> {
    let counted = stat.has_counts() && !stat.is_submodule() && in_place_of_counts(stat).is_none();
    counted.then_some((stat.additions as u64, stat.deletions as u64))
}

/// Lines added and removed, with their signs. One of the two that is none is left out: there
/// is a column for each.
pub fn line_counts(added: u64, deleted: u64) -> (String, String) {
    let shown = |lines: u64, other: u64, text: String| match lines {
        0 if other > 0 => String::new(),
        _ => text,
    };
    (
        shown(added, deleted, added_text(added)),
        shown(deleted, added, deleted_text(deleted)),
    )
}

/// `34,572 lines added, 14,093 removed`, to be read out.
pub fn spoken_lines(added: u64, deleted: u64) -> String {
    let lines = if added == 1 { "line" } else { "lines" };
    let (added, deleted) = (group_digits(added), group_digits(deleted));
    format!("{added} {lines} added, {deleted} removed")
}

pub fn added_text(lines: u64) -> String {
    format!("+{}", group_digits(lines))
}

pub fn deleted_text(lines: u64) -> String {
    format!("\u{2212}{}", group_digits(lines))
}

/// A row below the one of its group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableRow {
    /// Its place in the change list.
    File(usize),
    Folder(Folder),
}

/// The files of a group that are in one folder, without those in folders below it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    /// Empty for the top folder of the repository.
    pub path: String,
    /// `path` without what all folders of the table start with.
    pub name: String,
    pub tally: Tally,
    /// The file a press opens: the first that is not reviewed, else the first.
    pub opens: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableGroup {
    pub bucket: TriageBucket,
    pub tally: Tally,
    /// The file a press opens: the first that is not reviewed, else the first.
    pub opens: usize,
    pub rows: Vec<TableRow>,
    /// How many of `rows` show before the rest is asked for.
    pub shown: usize,
    /// What `rows` after those come to.
    pub rest: Tally,
}

impl TableGroup {
    /// `9 more folders`, on the row that opens them. `None` when all of them show.
    pub fn more_label(&self) -> Option<String> {
        let more = self.rows.len() - self.shown;
        (more > 0).then(|| match self.rows[0] {
            TableRow::File(_) => super::count(more, "more file", "more files"),
            TableRow::Folder(_) => super::count(more, "more folder", "more folders"),
        })
    }

    /// What the same row says while all of them show.
    pub fn fewer_label(&self) -> &'static str {
        match self.rows.first() {
            Some(TableRow::File(_)) => "Show fewer files",
            _ => "Show fewer folders",
        }
    }
}

/// A row of the table as it is drawn, by its place in [`FileTable::groups`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableLine {
    Group(usize),
    /// A group of one file, in one row with it: two would say the same.
    Single(usize, usize),
    Row(usize, usize),
    /// Opens the rest of a group's rows, or closes them again.
    More(usize),
}

/// The files of a review, counted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileTable {
    pub groups: Vec<TableGroup>,
    /// The changed lines of the biggest group, once all of them are counted.
    most: Option<u64>,
    /// Every file has a row of its own.
    pub names_all: bool,
}

impl FileTable {
    /// The table of the files `order` names, in that order.
    pub fn of(entries: &[ReviewedFileEntry], order: &[usize]) -> Self {
        let files = || order.iter().filter_map(|&at| Some((at, entries.get(at)?)));
        let names_all = order.len() <= NAMED_FILES;
        let counting = files().any(|(_, entry)| !entry.stat.has_counts());
        let of_bucket = |bucket: TriageBucket| -> Vec<(usize, &ReviewedFileEntry)> {
            files()
                .filter(|(_, entry)| entry.effective_bucket == bucket)
                .collect()
        };
        let parts = TriageBucket::ALL.map(|bucket| (bucket, of_bucket(bucket)));
        // How much a group is, by its files as long as not all lines are counted.
        let size = |tally: &Tally| match counting {
            true => tally.files as u64,
            false => tally.lines(),
        };
        let tallies = parts.iter().map(|(_, files)| tally(files));
        let biggest = tallies.map(|tally| size(&tally)).max().unwrap_or(0);

        let mut groups = Vec::new();
        for (bucket, of_group) in &parts {
            let Some(opens) = opens(of_group) else {
                continue;
            };
            let bucket = *bucket;
            let all = tally(of_group);
            let again = bucket == TriageBucket::StaleOrFlagged;
            let (rows, limit) = if names_all || again {
                let rows = of_group.iter().map(|(at, _)| TableRow::File(*at)).collect();
                (rows, if names_all { NAMED_FILES } else { AGAIN_SHOWN })
            } else if size(&all) * FOLDERS_FROM >= biggest {
                (folder_rows(of_group, counting), FOLDERS_SHOWN)
            } else {
                (Vec::new(), FOLDERS_SHOWN)
            };
            // A row that opens a single other one takes as much room as that one.
            let shown = if rows.len() <= limit + 1 {
                rows.len()
            } else {
                limit
            };
            groups.push(TableGroup {
                bucket,
                tally: all,
                opens,
                rest: rest(&rows[shown..], entries),
                rows,
                shown,
            });
        }
        name_folders(&mut groups);
        let most = groups.iter().map(|group| group.tally.lines()).max();
        Self {
            groups,
            most: most.filter(|_| !counting),
            names_all,
        }
    }

    /// How long the bar of `lines` changed lines is, against the one of the biggest group.
    /// `None` while lines are still counted: a bar that has been drawn keeps its length.
    pub fn share(&self, lines: u64) -> Option<f32> {
        let most = self.most?;
        Some(match most {
            0 => 0.0,
            most => lines as f32 / most as f32,
        })
    }

    /// The rows from the top to the bottom. `whole` says of which groups all of them show.
    pub fn lines(&self, whole: impl Fn(TriageBucket) -> bool) -> Vec<TableLine> {
        let mut lines = Vec::new();
        for (at, group) in self.groups.iter().enumerate() {
            if let [TableRow::File(file)] = group.rows[..] {
                lines.push(TableLine::Single(at, file));
                continue;
            }
            lines.push(TableLine::Group(at));
            let more = group.more_label().is_some();
            let shown = match whole(group.bucket) {
                true => group.rows.len(),
                false => group.shown,
            };
            lines.extend((0..shown).map(|row| TableLine::Row(at, row)));
            lines.extend(more.then_some(TableLine::More(at)));
        }
        lines
    }
}

fn opens(files: &[(usize, &ReviewedFileEntry)]) -> Option<usize> {
    let left = files.iter().find(|(_, entry)| !entry.is_read());
    left.or(files.first()).map(|(at, _)| *at)
}

fn tally(files: &[(usize, &ReviewedFileEntry)]) -> Tally {
    let mut all = Tally::default();
    for (_, entry) in files {
        all.add(entry);
    }
    all
}

fn rest(rows: &[TableRow], entries: &[ReviewedFileEntry]) -> Tally {
    let mut all = Tally::default();
    for row in rows {
        match row {
            TableRow::File(at) => entries.get(*at).into_iter().for_each(|e| all.add(e)),
            TableRow::Folder(folder) => all.join(&folder.tally),
        }
    }
    all
}

/// Gives the folders the names they show: without the part that every one of the table starts
/// with. In one group alone it would stay, and one folder would read two ways.
fn name_folders(groups: &mut [TableGroup]) {
    let rows = |groups: &[TableGroup]| -> Vec<String> {
        let rows = groups.iter().flat_map(|group| &group.rows);
        let folders = rows.filter_map(|row| match row {
            TableRow::Folder(folder) => Some(folder.path.clone()),
            TableRow::File(_) => None,
        });
        folders.collect()
    };
    let shared = shared_start(rows(groups).iter().map(String::as_str));
    for row in groups.iter_mut().flat_map(|group| &mut group.rows) {
        if let TableRow::Folder(folder) = row {
            folder.name = match folder.path.as_str() {
                "" => "Top folder".to_string(),
                path => path[shared..].to_string(),
            };
        }
    }
}

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// The folders of a group, the biggest change first. While lines are counted the ones with the
/// most files come first, so that the order changes once and not with every answer. Empty when
/// there is one only: its row would say what the group's does.
fn folder_rows(files: &[(usize, &ReviewedFileEntry)], counting: bool) -> Vec<TableRow> {
    let mut places: HashMap<&str, usize> = HashMap::new();
    let mut folders: Vec<(&str, Vec<(usize, &ReviewedFileEntry)>)> = Vec::new();
    for (at, entry) in files {
        let path = folder_of(&entry.stat.path);
        let place = *places.entry(path).or_insert_with(|| {
            folders.push((path, Vec::new()));
            folders.len() - 1
        });
        folders[place].1.push((*at, entry));
    }
    if folders.len() < 2 {
        return Vec::new();
    }
    let mut rows: Vec<Folder> = folders
        .into_iter()
        .filter_map(|(path, files)| {
            Some(Folder {
                path: path.to_string(),
                name: String::new(),
                tally: tally(&files),
                opens: opens(&files)?,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        let size = |folder: &Folder| match counting {
            true => 0,
            false => folder.tally.lines(),
        };
        size(b)
            .cmp(&size(a))
            .then(b.tally.files.cmp(&a.tally.files))
            .then_with(|| a.path.cmp(&b.path))
    });
    rows.into_iter().map(TableRow::Folder).collect()
}

/// How many bytes all of `paths` start with, up to a `/`, and never the whole of one: a folder
/// that holds the others keeps its last name.
fn shared_start<'a>(paths: impl Iterator<Item = &'a str>) -> usize {
    let mut shared: Option<&str> = None;
    for path in paths {
        let above = path.rfind('/').map_or(0, |at| at + 1);
        let mut start = &path[..above];
        if let Some(shared) = shared {
            while !shared.starts_with(start) {
                let shorter = start.trim_end_matches('/').rfind('/');
                start = &start[..shorter.map_or(0, |at| at + 1)];
            }
        }
        shared = Some(start);
    }
    shared.map_or(0, str::len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overview::sample::{SamplePage, review};
    use crate::store::DerivedStatus;

    fn file(path: &str, bucket: TriageBucket, lines: usize) -> ReviewedFileEntry {
        let mut entry = review(SamplePage::Branch).entries.remove(0);
        entry.stat.path = path.to_string();
        entry.stat.additions = lines;
        entry.stat.deletions = 0;
        entry.base_bucket = bucket;
        entry.effective_bucket = bucket;
        entry
    }

    fn table(entries: &[ReviewedFileEntry]) -> FileTable {
        let order: Vec<usize> = (0..entries.len()).collect();
        FileTable::of(entries, &order)
    }

    /// The table as text: a line per row, the ones below a group indented.
    fn drawn(entries: &[ReviewedFileEntry], whole: bool) -> Vec<String> {
        let table = table(entries);
        let path = |at: usize| entries[at].stat.path.clone();
        let line = |line: TableLine| match line {
            TableLine::Group(at) => format!("{:?}", table.groups[at].bucket),
            TableLine::Single(at, file) => {
                format!("{:?}: {}", table.groups[at].bucket, path(file))
            }
            TableLine::More(at) => match whole {
                true => format!("  {}", table.groups[at].fewer_label()),
                false => format!("  {}", table.groups[at].more_label().unwrap()),
            },
            TableLine::Row(group, at) => match &table.groups[group].rows[at] {
                TableRow::File(at) => format!("  {}", path(*at)),
                TableRow::Folder(folder) => format!("  {} ({})", folder.name, folder.tally.files),
            },
        };
        table.lines(|_| whole).into_iter().map(line).collect()
    }

    fn many(folders: &[(&str, usize, usize)]) -> Vec<ReviewedFileEntry> {
        let files = |(folder, files, lines): &(&str, usize, usize)| {
            let (folder, lines) = (folder.to_string(), *lines);
            let folder = if folder.is_empty() {
                folder
            } else {
                folder + "/"
            };
            (0..*files).map(move |n| file(&format!("{folder}f{n}.rs"), TriageBucket::Source, lines))
        };
        folders.iter().flat_map(files).collect()
    }

    #[test]
    fn a_small_review_names_its_files_and_a_group_of_one_is_one_row() {
        let entries = review(SamplePage::PullRequest).entries;
        assert_eq!(
            drawn(&entries, false),
            [
                "StaleOrFlagged: src/auth/refresh.rs",
                "Source",
                "  src/auth/client.rs",
                "  src/auth/mod.rs",
                "  src/auth/session.rs",
                "Tests: tests/refresh_race.rs",
                "ConfigAndBuild: Cargo.toml",
                "Docs: docs/auth.md",
                "GeneratedOrBinary",
                "  Cargo.lock",
                "  docs/refresh-latency.png",
            ]
        );
    }

    #[test]
    fn files_or_folders_is_one_decision_for_the_whole_review() {
        let mut entries = many(&[("src/a", 6, 10), ("src/b", 6, 10)]);
        assert!(table(&entries).names_all);
        assert_eq!(drawn(&entries, false).len(), 13);

        // One file more, in a group of its own: no group names files now.
        entries.push(file("docs/guide.md", TriageBucket::Docs, 40));
        assert!(!table(&entries).names_all);
        assert_eq!(
            drawn(&entries, false),
            ["Source", "  a (6)", "  b (6)", "Docs"]
        );
    }

    #[test]
    fn a_large_review_shows_the_biggest_folders_and_counts_the_rest() {
        let entries = review(SamplePage::ManyFiles).entries;
        let source = [
            "Source",
            "  gateway/src (14)",
            "  gateway/src/auth (11)",
            "  gateway/src/limits (9)",
            "  client/src (8)",
        ];
        let folded = drawn(&entries, false);
        assert_eq!(
            folded[..3],
            [
                "StaleOrFlagged",
                "  crates/gateway/src/auth/refresh.rs",
                "  crates/client/src/session.rs",
            ]
        );
        assert_eq!(folded[3..8], source);
        assert_eq!(
            folded[8..],
            [
                "  3 more folders",
                "Tests",
                "  gateway/tests (12)",
                "  client/tests (6)",
                // Too little to say where, beside the others.
                "ConfigAndBuild",
                "Docs",
                "GeneratedOrBinary",
            ]
        );
        let whole = drawn(&entries, true);
        assert_eq!(whole[3..8], source);
        assert_eq!(
            whole[8..12],
            [
                "  client/src/retry (5)",
                "  client/src/codec (4)",
                "  gateway/src/metrics (3)",
                "  Show fewer folders",
            ]
        );
        let table = table(&entries);
        assert_eq!(table.groups[1].rest.files, 12);
        assert_eq!(table.groups[1].rest.reviewed, 1);
    }

    #[test]
    fn a_row_never_stands_for_a_single_other_one() {
        let five = [
            ("a", 9, 5),
            ("b", 1, 4),
            ("c", 1, 3),
            ("d", 1, 2),
            ("e", 1, 1),
        ];
        let five = five.map(|(folder, files, lines)| (folder, files, lines * 10));
        assert_eq!(drawn(&many(&five), false).len(), 6);
        let six = [&five[..], &[("f", 1, 1)]].concat();
        let six = drawn(&many(&six), false);
        assert_eq!(six.len(), 6);
        assert_eq!(six[5], "  2 more folders");
    }

    #[test]
    fn what_all_folders_start_with_is_left_out_but_never_a_whole_name() {
        let names = |folders: &[&str]| {
            let folders: Vec<_> = folders.iter().map(|folder| (*folder, 7, 1)).collect();
            let rows = drawn(&many(&folders), true);
            rows[1..]
                .iter()
                .map(|row| row.trim().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&["crates/a/src", "crates/b"]), ["a/src (7)", "b (7)"]);
        // A folder that holds the others keeps its own name.
        assert_eq!(names(&["crates/a", "crates/a/src"]), ["a (7)", "a/src (7)"]);
        // Half of a name is no folder.
        assert_eq!(
            names(&["core/a", "corner/a"]),
            ["core/a (7)", "corner/a (7)"]
        );
        assert_eq!(names(&["", "src/ui"]), ["Top folder (7)", "src/ui (7)"]);
        // One folder of another group is enough for it to stay everywhere: no folder of the
        // table reads two ways.
        let mut two = many(&[("crates/a", 7, 1), ("crates/b", 7, 1)]);
        for path in ["crates/a/t.rs", "tools/t.rs"] {
            two.push(file(path, TriageBucket::Tests, 5));
        }
        assert_eq!(
            drawn(&two, false),
            [
                "Source",
                "  crates/a (7)",
                "  crates/b (7)",
                "Tests",
                "  crates/a (1)",
                "  tools (1)"
            ]
        );
        assert_eq!(names(&["é/ü/a", "é/ü/b"]), ["a (7)", "b (7)"]);
        // One folder says nothing the group does not.
        assert_eq!(drawn(&many(&[("src/ui", 20, 1)]), false), ["Source"]);
    }

    #[test]
    fn files_to_look_at_again_come_first_and_by_name_up_to_a_number() {
        let mut entries = many(&[("src", 30, 4)]);
        for entry in &mut entries[10..23] {
            entry.status = DerivedStatus::Stale;
            entry.effective_bucket = TriageBucket::StaleOrFlagged;
        }
        let rows = drawn(&entries, false);
        assert_eq!(rows[0], "StaleOrFlagged");
        assert_eq!(rows[1], "  src/f10.rs");
        assert_eq!(rows[9], "  5 more files");
        assert_eq!(rows[10], "Source");
        assert_eq!(drawn(&entries, true)[14], "  Show fewer files");
    }

    #[test]
    fn a_group_and_a_folder_open_their_first_file_that_is_not_reviewed() {
        let mut entries = many(&[("a", 7, 9), ("b", 7, 1)]);
        let table_of = |entries: &[ReviewedFileEntry]| {
            let table = table(entries);
            let TableRow::Folder(b) = &table.groups[0].rows[1] else {
                panic!("folders");
            };
            (table.groups[0].opens, b.opens)
        };
        assert_eq!(table_of(&entries), (0, 7));
        entries[0].status = DerivedStatus::Reviewed;
        entries[7].status = DerivedStatus::Reviewed;
        assert_eq!(table_of(&entries), (1, 8));
        entries
            .iter_mut()
            .for_each(|e| e.status = DerivedStatus::Reviewed);
        assert_eq!(table_of(&entries), (0, 7), "with nothing left, the first");
    }

    #[test]
    fn a_bar_is_as_long_as_its_lines_and_filled_with_what_is_reviewed() {
        let mut entries = vec![
            file("src/a.rs", TriageBucket::Source, 300),
            file("src/b.rs", TriageBucket::Source, 100),
            file("tests/a.rs", TriageBucket::Tests, 200),
        ];
        entries[1].status = DerivedStatus::Reviewed;
        let table = table(&entries);
        let source = &table.groups[0].tally;
        assert_eq!(table.share(source.lines()), Some(1.0));
        assert_eq!(table.share(200), Some(0.5));
        assert_eq!(source.done(), 0.25, "of the lines, not of the files");
        assert_eq!(
            source.spoken(),
            "2 files, 400 lines added, 0 removed, 1 reviewed"
        );
    }

    #[test]
    fn pictures_and_binaries_count_as_files_without_lines() {
        let mut entries = vec![
            file("a.png", TriageBucket::GeneratedOrBinary, 0),
            file("b.bin", TriageBucket::GeneratedOrBinary, 0),
        ];
        for entry in &mut entries {
            entry.stat.is_binary = true;
        }
        entries[0].status = DerivedStatus::Reviewed;
        let table = table(&entries);
        let tally = &table.groups[0].tally;
        assert_eq!((tally.files, tally.reviewed), (2, 1));
        assert_eq!(tally.line_counts(), None);
        assert!(!tally.is_counting());
        assert_eq!(tally.done(), 0.5, "of the files, where there are no lines");
        assert_eq!(table.share(tally.lines()), Some(0.0));
    }

    #[test]
    fn a_folder_has_its_place_once_all_lines_are_counted_and_not_before() {
        let counted = many(&[("a", 6, 1), ("b", 5, 50), ("c", 4, 9)]);
        let folders = |entries: &[ReviewedFileEntry]| drawn(entries, false)[1..].to_vec();
        let mut entries = counted.clone();
        for entry in &mut entries {
            entry.stat.stats_pending = true;
            entry.stat.net_diff_hash.clear();
        }
        let waiting = ["  a (6)", "  b (5)", "  c (4)"];
        for at in 0..entries.len() {
            assert_eq!(folders(&entries), waiting, "{at} counted");
            let table = table(&entries);
            assert_eq!(table.share(10), None, "no bar that would change its length");
            assert!(table.groups[0].tally.is_counting());
            assert_eq!(table.groups[0].tally.line_counts(), None);
            entries[at] = counted[at].clone();
        }
        assert_eq!(folders(&entries), ["  b (5)", "  c (4)", "  a (6)"]);
        assert!(table(&entries).share(10).is_some());
    }

    #[test]
    fn a_side_without_lines_is_left_out() {
        let text = |added, deleted| {
            let (added, deleted) = line_counts(added, deleted);
            format!("{added}|{deleted}")
        };
        assert_eq!(text(34572, 14093), "+34,572|\u{2212}14,093");
        assert_eq!(text(5, 0), "+5|");
        assert_eq!(text(0, 5), "|\u{2212}5");
        assert_eq!(text(0, 0), "+0|\u{2212}0");
    }

    #[test]
    fn a_review_without_files_has_no_table() {
        assert!(table(&[]).groups.is_empty());
        assert!(table(&[]).lines(|_| true).is_empty());
    }
}
