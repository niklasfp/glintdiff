//! The change of a Code Mode edit as its approval card shows it.
//!
//! The text comes from the agent, so from a model: it is what the agent says it will write, not
//! what GlintDiff checked. This module turns it into a bounded list of rows both apps draw
//! ([`ProposedChange`]): a diff against the file on disk where the text the agent wants to
//! replace is there exactly once, the text as the agent sent it where it is not, and a sentence
//! where the agent sent none or sent it in a form GlintDiff cannot read. Nothing is guessed, and
//! what a cap or a rule leaves out is said in the rows.
//!
//! Agents send the text in different places and shapes ([`ChangeSources`]). It is made on the
//! turn's own thread, once per request that is shown, and reads only regular files inside the
//! working tree. A frontend draws the rows and decides nothing about them.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::code_mode::{PermissionKind, part_inside};
use super::patch_text::{self, Action, Chunk, Fit, Misfit};
use super::permission_request::named_paths;
use crate::MAX_FILE_BYTES;
use crate::diff::{DiffLine, DiffLineKind, DiffOptions, FileDiff, compute_file_diff};
use crate::paths::shown_in_tree;
use crate::store::is_bidi_control;

/// What a card says above the change.
pub const AS_THE_AGENT_DESCRIBES_IT: &str = "The change, as the agent describes it:";

/// The most rows of changed files' lines a card holds, over all its files.
pub const MAX_CHANGE_LINES: usize = 400;
/// The most characters of those lines, over all its files.
pub const MAX_CHANGE_CHARS: usize = 60_000;
/// The most characters of one line.
pub const MAX_CHANGE_LINE_CHARS: usize = 1_000;
/// The most files a card shows the changes of. The others are named.
pub const MAX_CHANGE_FILES: usize = 20;
/// The most files it names.
pub const MAX_CHANGE_NAMES: usize = 1_000;
/// The most files the two forms of a change are compared for.
const MAX_COMPARED_FILES: usize = 1_000;
/// The most separate changes that are looked for in files, over all files of a card.
pub const MAX_CHANGE_PIECES: usize = 200;
/// The most text the agent sent, both sides of all its files together, that is compared.
pub const MAX_CHANGE_BYTES: usize = 2 * 1024 * 1024;

const NO_TEXT: &str =
    "The agent did not send the text of this change, so GlintDiff cannot show it.";
const NO_TEXT_FOR_FILE: &str = "The agent did not send what changes in this file.";
const UNREADABLE: &str =
    "The agent sent this change in a form GlintDiff cannot read, so it is not shown.";
const PARTS_LEFT_OUT: &str = "Parts of this change are left out.";
const LOOK_THE_SAME: &str = "The removed and the added lines look the same here: they differ in";
const IS_DELETED: &str = "The file is deleted.";
const AGENT_DELETES: &str = "The agent deletes this file";
const TOO_LARGE: &str = "This change is too large to compare, so it is not shown.";

/// The most text read from disk for one card, over all its files.
pub const MAX_CHANGE_DISK_BYTES: usize = 8 * 1024 * 1024;
/// What looking for the lines of patches may cost for one card, about one for each byte that is
/// looked at.
const MAX_CHANGE_SEARCH_BYTES: usize = 16 * 1024 * 1024;
/// Above the change as a request's input has it, when its diff may say something else.
const OTHER_FORM: &str = "The agent sent this change in a second form, and GlintDiff cannot tell \
    that both say the same. The second one:";
const OTHER_FORM_UNREADABLE: &str = "The agent also sent this change in a form GlintDiff cannot \
    read, so it cannot tell that both say the same.";

/// One row of the change on a card, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChangeRow {
    /// A file, with the lines its change adds and removes; `None` when that is not known.
    File {
        path: String,
        counts: Option<(usize, usize)>,
    },
    /// A sentence of GlintDiff's about the change or the file above it.
    Note(String),
    /// Unchanged lines between two parts of a file that are not shown.
    Gap,
    Line(ChangeLine),
    /// What the caps left out, in a sentence.
    LeftOut(String),
}

/// A line of the change, safe to draw: [`visible_text`] has been applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeLine {
    pub kind: DiffLineKind,
    /// The line's number in the file: the new one, or the old one of a removed line. `None`
    /// when GlintDiff does not know where in the file the text goes.
    pub number: Option<u32>,
    pub text: String,
    /// The byte ranges of `text` that differ from the line this one replaces.
    pub emphasis: Vec<std::ops::Range<usize>>,
    /// What stands for the rest of a line that is too long to show whole.
    pub cut: Option<String>,
}

/// The change of one permission request, as its card shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProposedChange {
    pub rows: Vec<ChangeRow>,
}

impl ProposedChange {
    /// Whether the agent sent text the card shows, so that [`AS_THE_AGENT_DESCRIBES_IT`] is
    /// true of it.
    pub fn shows_text(&self) -> bool {
        self.rows.iter().any(|row| {
            matches!(
                row,
                ChangeRow::File {
                    counts: Some(_),
                    ..
                }
            )
        })
    }

    /// What is left out of the change, for a card that does not show all of its rows at once:
    /// it says so where it is read before the answer.
    pub fn left_out(&self) -> Option<&str> {
        let mut said = self.rows.iter().filter_map(|row| match row {
            ChangeRow::LeftOut(words) => Some(words.as_str()),
            ChangeRow::Line(line) if line.cut.is_some() => Some(PARTS_LEFT_OUT),
            _ => None,
        });
        match (said.next(), said.next()) {
            (Some(_), Some(_)) => Some(PARTS_LEFT_OUT),
            (first, _) => first,
        }
    }
}

/// The change of one file as an ACP diff block has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SentDiff {
    pub path: PathBuf,
    pub old: Option<String>,
    pub new: String,
}

/// Where the text of a change can be. A request need not repeat what the call was announced
/// with, and some agents say it only there.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ChangeSources<'a> {
    pub request_diffs: &'a [SentDiff],
    pub request_input: Option<&'a Value>,
    pub announced_diffs: &'a [SentDiff],
    pub announced_input: Option<&'a Value>,
}

/// What a card shows of a call's change, and the text an approval of it holds for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Proposed {
    pub change: ProposedChange,
    /// The text of each input the card was made from, one by one. What the agent sent and the
    /// card does not come from is not here, so it is not approved with it.
    pub approves: Vec<EditText>,
    /// The files those inputs name.
    pub files: Vec<PathBuf>,
    /// The files whose change the card shows, by the names the diffs and patches it is made
    /// from give them, one that is renamed under both.
    pub shown: Vec<PathBuf>,
    /// The files the card is about as they were when it was made.
    pub versions: Versions,
}

/// Which version of each file a card was made from, so that it can be told later whether the
/// card is still true: the rows alone cannot, since they leave out what no cap has room for.
pub(crate) type Versions = BTreeMap<PathBuf, Version>;

/// A file as it was on disk at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Version {
    /// Not there, or not in the worktree, or not to be looked at.
    Absent,
    /// What was in it.
    Content([u8; 32]),
    /// A file whose content is not read: whether it is a regular file, its size and when it
    /// was written.
    Unread(bool, u64, Option<std::time::SystemTime>),
}

/// The change a card shows for a call of `kind` that names `paths`, or `None` for a call that
/// is no edit.
///
/// A command, a fetch, a read or a search never has one, whatever diffs it is sent with: its
/// card is about what it runs, fetches or opens. A tool of no usual kind has one only when it is
/// sent with a diff, which is of a file by what it is. Its input is no proof of that: `path` and
/// `content` can be of a file on another computer, so its card lists them instead.
pub(crate) fn proposed_change(
    workdir: &Path,
    kind: PermissionKind,
    paths: &[PathBuf],
    sources: ChangeSources<'_>,
) -> Option<Proposed> {
    let edits = matches!(
        kind,
        PermissionKind::Edit | PermissionKind::Delete | PermissionKind::Move
    );
    let sources = match kind {
        _ if edits => sources,
        PermissionKind::Other => ChangeSources {
            request_input: None,
            announced_input: None,
            ..sources
        },
        _ => return None,
    };
    let root = workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf());
    let mut card = Card::new(&root, workdir);
    let mut unreadable = false;
    // The inputs that count so far: the announcement's only when the request says too little.
    let mut inputs: Vec<&Value> = Vec::new();
    let mut found = None;
    for (diffs, input) in [
        (sources.request_diffs, sources.request_input),
        (sources.announced_diffs, sources.announced_input),
    ] {
        inputs.extend(input);
        let from_input = input.map_or(Sent::Nothing, |input| from_input(input, paths, &card));
        if !diffs.is_empty() {
            let other = match from_input {
                Sent::Files(files) => Some(files),
                Sent::Unreadable => {
                    unreadable = true;
                    None
                }
                Sent::Nothing => None,
            };
            found = Some((from_diffs(diffs, &card), other));
            break;
        }
        match from_input {
            Sent::Files(files) => {
                found = Some((files, None));
                break;
            }
            Sent::Unreadable => unreadable = true,
            Sent::Nothing => {}
        }
    }
    // An approval of a change nobody could read holds for the text the request was made with.
    if found.is_none() && !EditText::of(sources.request_input).is_empty() {
        inputs.truncate(1);
    }
    card.replace_all = inputs.iter().any(|input| asks_to_replace_all(input));
    let files: Vec<PathBuf> = inputs
        .iter()
        .flat_map(|input| EditText::paths(Some(input)))
        .collect();
    let mut approves: Vec<EditText> = Vec::new();
    for input in inputs {
        let text = EditText::of(Some(input));
        if !text.is_empty() && !approves.contains(&text) {
            approves.push(text);
        }
    }
    let shown: Vec<PathBuf> = found
        .iter()
        .flat_map(|(files, other)| files.iter().chain(other.iter().flatten()))
        .flat_map(|file| [Some(&file.path), file.moved_from.as_ref()])
        .flatten()
        .cloned()
        .collect();
    let change = match found {
        Some((sent, other)) => card.build(sent, other, unreadable, paths),
        None if unreadable => card.without_text(paths, UNREADABLE),
        None if edits => card.without_text(paths, NO_TEXT),
        None => return None,
    };
    for path in paths
        .iter()
        .chain(&files)
        .chain(&shown)
        .take(MAX_CHANGE_NAMES)
    {
        card.note_version(path);
    }
    Some(Proposed {
        change,
        approves,
        files,
        shown,
        versions: card.versions,
    })
}

/// `path` as the card names it: from the working tree where it lies in it, on one line.
fn shown_path(workdir: &Path, path: &Path) -> String {
    one_line(&shown_in_tree(path.strip_prefix(workdir).unwrap_or(path)))
}

/// One change of a file: what it replaces and with what.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Piece {
    /// `None` when the agent sent what the whole file is to hold.
    old: Option<String>,
    new: String,
    /// Where the agent says it goes, for a hunk of a patch.
    lines: Option<HunkLines>,
}

/// The lines a hunk replaces, once the hunks before it are made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HunkLines {
    start: usize,
    /// It replaces no line: it only adds.
    adds: bool,
    /// It leaves no line.
    removes: bool,
}

/// The pieces of one file, in the order the agent sent them.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SentFile {
    path: PathBuf,
    pieces: Vec<Piece>,
    deletes: bool,
    /// It came as a patch in which every line ends as on Windows.
    windows_patch: bool,
    /// What the header of its patch says besides that it is of this file.
    header_note: Option<String>,
    /// What it says of the file's mode ([`mode_note`]).
    mode_note: Option<String>,
    /// How the patch says to find its pieces, when it goes by their lines alone.
    chunks: Vec<Chunk>,
    /// The file it is made from, when the patch gives it another name.
    moved_from: Option<PathBuf>,
}

impl SentFile {
    fn new(path: PathBuf, pieces: Vec<Piece>) -> Self {
        Self {
            path,
            pieces,
            deletes: false,
            windows_patch: false,
            header_note: None,
            mode_note: None,
            chunks: Vec::new(),
            moved_from: None,
        }
    }

    /// Where the text it changes is now.
    fn source(&self) -> &Path {
        self.moved_from.as_deref().unwrap_or(&self.path)
    }
}

/// A file that is named without its text.
struct Named<'a> {
    path: &'a Path,
    sent: Option<&'a SentFile>,
    /// The request itself does not name it.
    unnamed: bool,
    /// Nothing was sent for it.
    no_text: bool,
}

impl<'a> Named<'a> {
    fn only(path: &'a Path) -> Self {
        Self {
            path,
            sent: None,
            unnamed: false,
            no_text: false,
        }
    }

    fn sent(file: &'a SentFile, unnamed: bool) -> Self {
        Self {
            sent: Some(file),
            unnamed,
            ..Self::only(&file.path)
        }
    }
}

/// The files of a `*** Begin Patch` text. It names them itself.
fn from_patch_text(text: &str, card: &Card<'_>) -> Option<Vec<SentFile>> {
    let mut files = Vec::new();
    let mut named = HashSet::new();
    for patch in patch_text::parse(text)? {
        let path = PathBuf::from(&patch.path);
        // Also one file under two names is changed twice.
        if !named.insert(card.key(&path)) {
            return None;
        }
        let whole = |new: String| Piece {
            old: None,
            new,
            lines: None,
        };
        files.push(match patch.action {
            Action::Add(text) => SentFile::new(path, vec![whole(text)]),
            Action::Delete => SentFile {
                deletes: true,
                ..SentFile::new(path, vec![whole(String::new())])
            },
            Action::Update { to, chunks } => {
                let pieces = chunks
                    .iter()
                    .map(|chunk| Piece {
                        old: Some(chunk.old.join("\n")),
                        new: chunk.new.join("\n"),
                        lines: None,
                    })
                    .collect();
                let to = to.map(PathBuf::from);
                if let Some(to) = &to
                    && !named.insert(card.key(to))
                {
                    return None;
                }
                let header_note = to.as_ref().map(|to| {
                    renames(
                        &shown_path(card.workdir, &path),
                        &shown_path(card.workdir, to),
                    )
                });
                SentFile {
                    chunks,
                    header_note,
                    moved_from: to.is_some().then(|| path.clone()),
                    ..SentFile::new(to.unwrap_or(path), pieces)
                }
            }
        });
    }
    Some(files)
}

fn renames(from: &str, to: &str) -> String {
    format!("The patch also renames the file: {from} → {to}.")
}

enum Sent {
    Files(Vec<SentFile>),
    /// There is text of a change, in a form this module does not read.
    Unreadable,
    Nothing,
}

fn from_diffs(diffs: &[SentDiff], card: &Card<'_>) -> Vec<SentFile> {
    let mut files: Vec<SentFile> = Vec::new();
    let mut at: HashMap<PathBuf, usize> = HashMap::new();
    for diff in diffs {
        let piece = Piece {
            old: diff.old.clone(),
            new: diff.new.clone(),
            lines: None,
        };
        match at.entry(card.key(&diff.path)) {
            Entry::Occupied(index) => files[*index.get()].pieces.push(piece),
            Entry::Vacant(entry) => {
                entry.insert(files.len());
                files.push(SentFile::new(diff.path.clone(), vec![piece]));
            }
        }
    }
    files
}

/// What a key of an edit's input holds, under the names the agents have for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Role {
    /// The text to replace.
    Old,
    /// What it is replaced with.
    New,
    /// What the whole file is to hold.
    Whole,
    /// A patch, in a format of its own.
    Patch,
    /// A list of edits.
    List,
    /// Whether every place with the text is replaced.
    ReplaceAll,
}

const ROLES: &[(&str, Role)] = &[
    ("oldString", Role::Old),
    ("old_string", Role::Old),
    ("oldText", Role::Old),
    ("old_text", Role::Old),
    ("old_str", Role::Old),
    ("newString", Role::New),
    ("new_string", Role::New),
    ("newText", Role::New),
    ("new_text", Role::New),
    ("new_str", Role::New),
    ("content", Role::Whole),
    ("contents", Role::Whole),
    ("file_text", Role::Whole),
    ("file_content", Role::Whole),
    ("diff", Role::Patch),
    ("patch", Role::Patch),
    ("patchText", Role::Patch),
    ("new_source", Role::Patch),
    ("edits", Role::List),
    ("replaceAll", Role::ReplaceAll),
    ("replace_all", Role::ReplaceAll),
];

/// The text an edit's input carries, by what it is: what an approval of the edit holds for
/// ([`super::code_mode::Approval`]). The names agents have for one thing are one role, so the
/// same text under another of them is the same text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditText(BTreeMap<Role, BTreeSet<String>>);

impl EditText {
    pub fn of(input: Option<&Value>) -> Self {
        let mut text = Self::default();
        match input {
            Some(Value::String(patch)) => text.add(Role::Patch, patch.clone()),
            Some(Value::Object(map)) => {
                for (key, role) in ROLES {
                    match map.get(*key) {
                        // Not to replace every place is what leaving it out says.
                        None | Some(Value::Null | Value::Bool(false)) => {}
                        Some(Value::String(value)) => text.add(*role, value.clone()),
                        Some(value) => text.add(*role, value.to_string()),
                    }
                }
            }
            _ => {}
        }
        text
    }

    /// The files `input` names next to its text.
    pub fn paths(input: Option<&Value>) -> Vec<PathBuf> {
        named_paths(input)
    }

    /// Whether an input has the text of a change, or how it is made, under `key`.
    pub(super) fn is_key(key: &str) -> bool {
        ROLES.iter().any(|(name, _)| *name == key)
    }

    /// Whether `key` is `value` to ask for every place to be replaced.
    pub(super) fn is_replace_all(key: &str, value: &Value) -> bool {
        ROLES.contains(&(key, Role::ReplaceAll)) && *value != Value::Bool(false)
    }

    fn add(&mut self, role: Role, value: String) {
        self.0.entry(role).or_default().insert(value);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether every text of `other` is one of these, as what it is there.
    pub fn covers(&self, other: &Self) -> bool {
        other.0.iter().all(|(role, values)| {
            self.0
                .get(role)
                .is_some_and(|known| values.is_subset(known))
        })
    }

    /// The one text of `role`: `None` when there is none, `Some(None)` when there are several.
    fn one(&self, role: Role) -> Option<Option<&str>> {
        let values = self.0.get(&role)?;
        Some(
            (values.len() == 1)
                .then(|| values.first().map(String::as_str))
                .flatten(),
        )
    }
}

fn asks_to_replace_all(input: &Value) -> bool {
    EditText::of(Some(input))
        .one(Role::ReplaceAll)
        .is_some_and(|value| value == Some("true"))
}

/// The change an edit's input describes.
fn from_input(input: &Value, paths: &[PathBuf], card: &Card<'_>) -> Sent {
    let text = EditText::of(Some(input));
    let named: BTreeSet<PathBuf> = EditText::paths(Some(input)).into_iter().collect();
    let path = match (named.len(), paths) {
        (1, _) => named.first().cloned(),
        (0, [path]) => Some(path.clone()),
        _ => None,
    };
    let old = text.one(Role::Old);
    let new = text.one(Role::New);
    let whole = text.one(Role::Whole);
    let patch = text.one(Role::Patch);
    if text.one(Role::List).is_some() {
        return Sent::Unreadable;
    }
    let piece = match (old, new, whole, patch) {
        (None, None, None, None) => return Sent::Nothing,
        (Some(Some(old)), Some(Some(new)), None, None) => Piece {
            old: Some(old.to_string()),
            new: new.to_string(),
            lines: None,
        },
        (None, None, Some(Some(whole)), None) => Piece {
            old: None,
            new: whole.to_string(),
            lines: None,
        },
        (None, None, None, Some(Some(patch))) if patch_text::is_patch_text(patch) => {
            return from_patch_text(patch, card).map_or(Sent::Unreadable, Sent::Files);
        }
        (None, None, None, Some(Some(patch))) => {
            return match (parse_unified_diff(patch), path) {
                (Some(patch), Some(path)) => Sent::Files(vec![SentFile {
                    header_note: patch.header_note(&path, card),
                    mode_note: patch.mode,
                    deletes: patch.deletes,
                    windows_patch: patch.windows,
                    ..SentFile::new(path, patch.pieces)
                }]),
                _ => Sent::Unreadable,
            };
        }
        _ => return Sent::Unreadable,
    };
    match path {
        Some(path) => Sent::Files(vec![SentFile::new(path, vec![piece])]),
        None => Sent::Unreadable,
    }
}

struct UnifiedDiff {
    pieces: Vec<Piece>,
    deletes: bool,
    windows: bool,
    /// The file before and after, as the header names it: `None` for one that is not there.
    from: Option<String>,
    to: Option<String>,
    /// What its header says of the file's mode, in a sentence.
    mode: Option<String>,
}

/// What a patch says of the mode of its file that the lines do not show: `old` and `new` are
/// Git's modes before and after, `None` where the patch does not say.
fn mode_note(old: Option<&str>, new: Option<&str>) -> Option<String> {
    const FILE: &str = "100644";
    const PROGRAM: &str = "100755";
    const LINK: &str = "120000";
    let new = new.or(old)?;
    if new == LINK {
        return Some(match old {
            Some(LINK) => "The file is a symbolic link: the text is where it leads.".to_string(),
            _ => {
                "The patch makes the file a symbolic link: the text is where it leads.".to_string()
            }
        });
    }
    match (old, new) {
        (Some(old), new) if old == new => None,
        (None, FILE) => None,
        (None | Some(FILE), PROGRAM) => Some("The patch makes the file executable.".to_string()),
        (Some(PROGRAM), FILE) => Some("The file is no longer executable.".to_string()),
        (Some(LINK), FILE) => {
            Some("The patch makes the symbolic link an ordinary file.".to_string())
        }
        (_, new) => Some(format!(
            "The patch gives the file the mode {}.",
            one_line(new)
        )),
    }
}

impl UnifiedDiff {
    /// What the header says that the card would not: that the patch is of another file than
    /// `path`, or gives it another name.
    fn header_note(&self, path: &Path, card: &Card<'_>) -> Option<String> {
        let key = card.key(path);
        // Git puts `a/` and `b/` before a name, others nothing, and Copilot only the letter
        // before an absolute path.
        let is_path = |name: &str| {
            let bare = name
                .strip_prefix(['a', 'b'])
                .filter(|name| name.starts_with('/') || Path::new(name).is_absolute());
            [Some(name), bare, bare.map(|name| &name[1..])]
                .into_iter()
                .flatten()
                .any(|name| card.key(Path::new(name)) == key)
        };
        let shown = |name: &str| {
            let name = name
                .strip_prefix("a/")
                .or_else(|| name.strip_prefix("b/"))
                .unwrap_or(name);
            shown_path(card.workdir, Path::new(name))
        };
        match (self.from.as_deref(), self.to.as_deref()) {
            (Some(from), Some(to)) if is_path(from) != is_path(to) => {
                Some(renames(&shown(from), &shown(to)))
            }
            (Some(name), _) | (None, Some(name)) if !is_path(name) => Some(format!(
                "The patch itself names another file: {}.",
                shown(name)
            )),
            _ => None,
        }
    }
}

/// The name in a header line of a patch: without a time after it, and as it is where Git
/// quoted it.
fn header_name(text: &str) -> String {
    let text = text.split('\t').next().unwrap_or_default().trim_end();
    let Some(quoted) = text
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
    else {
        return text.to_string();
    };
    let mut name = Vec::new();
    let mut bytes = quoted.bytes().peekable();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            name.push(byte);
            continue;
        }
        match bytes.next() {
            Some(digit @ b'0'..=b'7') => {
                let mut code = u32::from(digit - b'0');
                for _ in 0..2 {
                    if let Some(digit) = bytes.next_if(|byte| matches!(byte, b'0'..=b'7')) {
                        code = code * 8 + u32::from(digit - b'0');
                    }
                }
                name.push(code as u8);
            }
            Some(b'n') => name.push(b'\n'),
            Some(b't') => name.push(b'\t'),
            Some(b'r') => name.push(b'\r'),
            Some(other) => name.push(other),
            None => {}
        }
    }
    String::from_utf8_lossy(&name).into_owned()
}

/// Reads a unified diff of one file. Strict: a line it does not know, a hunk whose lines do not
/// add up to its header, or a second file makes it `None`.
///
/// The lines of a hunk are joined as text split at every line break has them, so a file's last
/// line break is an empty last line: a diff that lists that line as context and one that does
/// not both match the file.
fn parse_unified_diff(text: &str) -> Option<UnifiedDiff> {
    const HEADERS: &[&str] = &[
        "index ",
        "deleted file mode ",
        "similarity index ",
        "dissimilarity index ",
        "copilot:",
    ];
    // A patch in which every line ends as on Windows was written that way, whatever the file
    // has. In any other a `\r` is the file's own.
    let windows = text.contains("\r\n")
        && text
            .split_inclusive('\n')
            .all(|line| line == "\n" || !line.ends_with('\n') || line.ends_with("\r\n"));
    let plain = if windows {
        Cow::Owned(unix_breaks(text))
    } else {
        Cow::Borrowed(text)
    };
    let mut lines = plain.split('\n').peekable();
    let (mut git, mut from, mut to) = (0, None, None);
    let (mut old_name, mut new_name) = (None, None);
    let (mut old_mode, mut new_mode) = (None, None);
    while let Some(line) = lines.next_if(|line| !line.starts_with("@@")) {
        if line.starts_with("diff --git ") {
            git += 1;
        } else if let Some(name) = line.strip_prefix("--- ") {
            if from.replace(header_name(name)).is_some() {
                return None;
            }
        } else if let Some(name) = line.strip_prefix("+++ ") {
            if to.replace(header_name(name)).is_some() {
                return None;
            }
        } else if let Some(name) = line.strip_prefix("rename from ") {
            old_name = Some(header_name(name));
        } else if let Some(name) = line.strip_prefix("rename to ") {
            new_name = Some(header_name(name));
        } else if let Some(mode) = line.strip_prefix("old mode ") {
            old_mode = Some(mode.trim_end());
        } else if let Some(mode) = ["new mode ", "new file mode ", "create file mode "]
            .iter()
            .find_map(|header| line.strip_prefix(header))
        {
            new_mode = Some(mode.trim_end());
        } else if let Some(mode) = line
            .strip_prefix("index ")
            .and_then(|index| index.trim_end().split_once(' '))
            .map(|(_, mode)| mode)
            && old_mode.is_none()
            && new_mode.is_none()
        {
            // The mode of a file that keeps it.
            (old_mode, new_mode) = (Some(mode), Some(mode));
        } else if !line.trim().is_empty() && !HEADERS.iter().any(|known| line.starts_with(known)) {
            return None;
        }
    }
    // Git names the file in both lines above its hunks.
    if git > 1 || from.is_some() != to.is_some() || git == 1 && from.is_none() {
        return None;
    }
    let null = |name: &Option<String>| {
        matches!(
            name.as_deref(),
            Some("/dev/null" | "a/dev/null" | "b/dev/null")
        )
    };
    let (creates, deletes) = (null(&from), null(&to));
    let mut pieces = Vec::new();
    while let Some(header) = lines.next() {
        if header.is_empty() && lines.clone().all(str::is_empty) {
            break;
        }
        let (old_count, new_start, new_count) = hunk_header(header)?;
        if old_count == 0 && new_count == 0 {
            return None;
        }
        let (mut old, mut new): (Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new());
        let (mut old_open, mut new_open) = (false, false);
        while old.len() < old_count || new.len() < new_count {
            let line = lines.next()?;
            let body = line.get(1..).unwrap_or_default();
            match line.as_bytes().first() {
                Some(b' ') => {
                    old.push(body);
                    new.push(body);
                }
                // Some tools leave the space of an empty context line out. What follows the
                // last line break is no line.
                Some(b'\r') if line == "\r" => {
                    old.push(line);
                    new.push(line);
                }
                None if lines.peek().is_some() => {
                    old.push(body);
                    new.push(body);
                }
                Some(b'-') => old.push(body),
                Some(b'+') => new.push(body),
                Some(b'\\') => old_open = true,
                _ => return None,
            }
            // The marker belongs to the line before it, which only what follows tells apart
            // for a removed line.
            if lines.peek().is_some_and(|next| next.starts_with('\\')) {
                match line.as_bytes().first() {
                    Some(b'-') => old_open = true,
                    Some(b'+') => new_open = true,
                    _ => (old_open, new_open) = (true, true),
                }
                lines.next();
            }
        }
        if old.len() != old_count || new.len() != new_count {
            return None;
        }
        // A line break the file's end gains or loses is the empty last line of one side.
        if old_open && !new_open && !new.is_empty() {
            new.push("");
        } else if new_open && !old_open && !old.is_empty() {
            old.push("");
        }
        pieces.push(Piece {
            old: (!creates).then(|| old.join("\n")),
            new: new.join("\n"),
            lines: Some(HunkLines {
                // A hunk that leaves nothing is said to start at the line before it.
                start: if new_count == 0 {
                    new_start.checked_add(1)?
                } else {
                    new_start.max(1)
                },
                adds: old_count == 0,
                removes: new_count == 0,
            }),
        });
    }
    // A new or deleted file is one hunk.
    if pieces.is_empty() || (creates || deletes) && pieces.len() != 1 || creates && deletes {
        return None;
    }
    Some(UnifiedDiff {
        pieces,
        deletes,
        windows,
        from: old_name.or(from).filter(|_| !creates),
        to: new_name.or(to).filter(|_| !deletes),
        mode: mode_note(old_mode, new_mode),
    })
}

/// The counts and the new start of `@@ -a,b +c,d @@`.
fn hunk_header(line: &str) -> Option<(usize, usize, usize)> {
    let rest = line.strip_prefix("@@ -")?;
    let (old, rest) = rest.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let range = |text: &str| -> Option<(usize, usize)> {
        match text.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((text.parse().ok()?, 1)),
        }
    };
    let (_, old_count) = range(old)?;
    let (new_start, new_count) = range(new)?;
    Some((old_count, new_start, new_count))
}

/// What is on disk where a file is to change.
enum OnDisk {
    Missing,
    Text(String),
    /// Not read, and why, as a sentence's start.
    Unread(&'static str),
}

/// The file at `path`, when it is a regular text file of the working tree `root` that is not
/// too large, nor more than `left` bytes. Follows symlinks only to where they stay inside.
fn read_file(root: &Path, path: &Path, left: usize) -> (OnDisk, Option<Version>) {
    const TOGETHER: &str = "The files of this change are too large to compare together";
    let Some(inside) = part_inside(root, path) else {
        return (OnDisk::Unread("This file is not in the worktree"), None);
    };
    let full = root.join(inside);
    let mut version = None;
    let disk = read_regular(&full, left, TOGETHER, &mut version);
    (disk, version)
}

/// [`read_file`] of the file at `full`. `version` is set when its content was read.
fn read_regular(
    full: &Path,
    left: usize,
    together: &'static str,
    version: &mut Option<Version>,
) -> OnDisk {
    match std::fs::symlink_metadata(full) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return OnDisk::Missing,
        Err(_) => return OnDisk::Unread("This file could not be read"),
        Ok(meta) if !meta.is_file() => return OnDisk::Unread("This is not a regular file"),
        Ok(meta) if meta.len() > MAX_FILE_BYTES as u64 => {
            return OnDisk::Unread("This file is too large to compare");
        }
        Ok(meta) if meta.len() > left as u64 => return OnDisk::Unread(together),
        Ok(_) => {}
    }
    let mut bytes = Vec::new();
    let read = std::fs::File::open(full)
        .and_then(|file| file.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut bytes));
    if read.is_err() {
        return OnDisk::Unread("This file could not be read");
    }
    if bytes.len() > MAX_FILE_BYTES {
        return OnDisk::Unread("This file is too large to compare");
    }
    *version = Some(Version::Content(Sha256::digest(&bytes).into()));
    if bytes.len() > left {
        return OnDisk::Unread(together);
    }
    match String::from_utf8(bytes) {
        Ok(text) if text.contains('\0') => OnDisk::Unread("This file is not text"),
        Ok(text) => OnDisk::Text(
            text.strip_prefix('\u{feff}')
                .map(str::to_string)
                .unwrap_or(text),
        ),
        Err(_) => OnDisk::Unread("This file is not UTF-8 text"),
    }
}

/// Why a piece has no place in the file.
enum NoPlace {
    Absent,
    /// It is not at the lines the agent gave.
    NotThere,
    Many(usize),
    /// It is there more than once, below where the patch says to look.
    ManyBelow,
    /// The agent named no text to replace.
    Unnamed,
    /// It was looked for as long as one card may take.
    GaveUp,
}

impl From<Misfit> for NoPlace {
    fn from(misfit: Misfit) -> Self {
        match misfit {
            Misfit::Absent => NoPlace::Absent,
            Misfit::Many => NoPlace::ManyBelow,
            Misfit::Unplaced => NoPlace::Unnamed,
            Misfit::GaveUp => NoPlace::GaveUp,
        }
    }
}

/// `text` with every piece made in turn.
fn apply(text: &str, pieces: &[Piece]) -> Result<String, NoPlace> {
    let mut text = text.to_string();
    for piece in pieces {
        let old = piece.old.as_deref().unwrap_or_default();
        if let Some(lines) = piece.lines {
            apply_hunk(&mut text, old, &piece.new, lines).ok_or(NoPlace::NotThere)?;
            continue;
        }
        if piece.old.is_none() {
            text.clone_from(&piece.new);
            continue;
        }
        if old.is_empty() {
            return Err(NoPlace::Unnamed);
        }
        let mut places = text.match_indices(old).map(|(at, _)| at);
        let at = match (places.next(), places.next()) {
            (None, _) => return Err(NoPlace::Absent),
            (Some(at), None) => at,
            (Some(_), Some(_)) => return Err(NoPlace::Many(places.count() + 2)),
        };
        text.replace_range(at..at + old.len(), &piece.new);
    }
    Ok(text)
}

/// Replaces the whole lines `old` at `lines` with `new`, when they are there.
fn apply_hunk(text: &mut String, old: &str, new: &str, lines: HunkLines) -> Option<()> {
    let start = match lines.start {
        0 => return None,
        1 => 0,
        n => text.match_indices('\n').nth(n - 2)?.0 + 1,
    };
    if lines.adds {
        text.insert_str(start, &format!("{new}\n"));
        return Some(());
    }
    let after = text.get(start..)?.strip_prefix(old)?;
    if !after.is_empty() && !after.starts_with('\n') {
        return None;
    }
    let mut end = start + old.len();
    // Lines that go take their line break with them.
    if lines.removes && after.starts_with('\n') {
        end += 1;
    }
    text.replace_range(start..end, new);
    Some(())
}

fn unix_breaks(text: &str) -> String {
    text.replace("\r\n", "\n")
}

#[cfg(test)]
thread_local! {
    /// How often a path was looked up on disk to tell which file it is.
    static PATHS_RESOLVED: Cell<usize> = const { Cell::new(0) };
}

/// Builds the rows of a card within its caps.
struct Card<'a> {
    root: &'a Path,
    workdir: &'a Path,
    replace_all: bool,
    rows: Vec<ChangeRow>,
    /// What was read from disk, so that a file is read once.
    disk: HashMap<PathBuf, Rc<OnDisk>>,
    /// Which version of each file the card is made from.
    versions: Versions,
    /// Which file each path is, so that a path is looked up once.
    keys: RefCell<HashMap<PathBuf, PathBuf>>,
    files_left: usize,
    lines_left: usize,
    chars_left: usize,
    bytes_left: usize,
    pieces_left: usize,
    disk_left: usize,
    /// What looking for lines may still cost ([`patch_text::apply`]).
    search_left: Cell<usize>,
}

/// A change that has its place: the whole file before and after it, and what the reviewer has
/// to know besides the lines.
struct Placed {
    old: String,
    new: String,
    note: Option<&'static str>,
}

impl<'a> Card<'a> {
    fn new(root: &'a Path, workdir: &'a Path) -> Self {
        Self {
            root,
            workdir,
            replace_all: false,
            rows: Vec::new(),
            disk: HashMap::new(),
            versions: Versions::new(),
            keys: RefCell::default(),
            files_left: MAX_CHANGE_FILES,
            lines_left: MAX_CHANGE_LINES,
            chars_left: MAX_CHANGE_CHARS,
            bytes_left: MAX_CHANGE_BYTES,
            pieces_left: MAX_CHANGE_PIECES,
            disk_left: MAX_CHANGE_DISK_BYTES,
            search_left: Cell::new(MAX_CHANGE_SEARCH_BYTES),
        }
    }

    fn on_disk(&mut self, path: &Path) -> Rc<OnDisk> {
        let key = self.key(path);
        if let Some(known) = self.disk.get(&key) {
            return known.clone();
        }
        let (disk, version) = read_file(self.root, path, self.disk_left);
        let disk = Rc::new(disk);
        if let Some(version) = version {
            self.versions.insert(key.clone(), version);
        }
        if let OnDisk::Text(text) = &*disk {
            self.disk_left = self.disk_left.saturating_sub(text.len());
        }
        self.disk.insert(key, disk.clone());
        disk
    }

    /// Keeps which version of the file at `path` is on disk, unless its content was read.
    fn note_version(&mut self, path: &Path) {
        let key = self.key(path);
        if self.versions.contains_key(&key) {
            return;
        }
        // Only the name inside the worktree is looked at, as when a file is read.
        let version = part_inside(self.root, path)
            .and_then(|inside| std::fs::symlink_metadata(self.root.join(inside)).ok())
            .map_or(Version::Absent, |meta| {
                Version::Unread(meta.is_file(), meta.len(), meta.modified().ok())
            });
        self.versions.insert(key, version);
    }

    /// One path for the same file, however it is named.
    fn key(&self, path: &Path) -> PathBuf {
        if let Some(key) = self.keys.borrow().get(path) {
            return key.clone();
        }
        #[cfg(test)]
        PATHS_RESOLVED.with(|resolved| resolved.set(resolved.get() + 1));
        let key = part_inside(self.root, path).unwrap_or_else(|| path.to_path_buf());
        self.keys
            .borrow_mut()
            .insert(path.to_path_buf(), key.clone());
        key
    }

    /// The rows made so far.
    fn take_change(&mut self) -> ProposedChange {
        ProposedChange {
            rows: std::mem::take(&mut self.rows),
        }
    }

    /// The files the request names, and the sentence that says why there is no text.
    fn without_text(&mut self, paths: &[PathBuf], sentence: &str) -> ProposedChange {
        // The paths of a request come from more than one place, so a file can be there twice.
        let mut seen = HashSet::new();
        let files: Vec<&PathBuf> = paths
            .iter()
            .filter(|path| seen.insert(self.key(path)))
            .collect();
        let files: Vec<Named> = files.iter().map(|path| Named::only(path)).collect();
        self.names(&files);
        self.note(sentence);
        self.take_change()
    }

    /// The names of files whose text is not shown, each with what else is to know of it.
    fn names(&mut self, files: &[Named<'_>]) {
        let more = files.len().saturating_sub(MAX_CHANGE_NAMES);
        for file in files.iter().take(MAX_CHANGE_NAMES) {
            self.rows.push(ChangeRow::File {
                path: shown_path(self.workdir, file.path),
                counts: None,
            });
            match file.sent {
                Some(sent) => {
                    self.about(sent, file.unnamed);
                    if sent.deletes {
                        self.note(IS_DELETED);
                    }
                }
                None => self.link_note(file.path),
            }
            if file.no_text {
                self.note(NO_TEXT_FOR_FILE);
            }
        }
        if more > 0 {
            let unit = if more == 1 { "file is" } else { "files are" };
            self.rows.push(ChangeRow::LeftOut(format!(
                "{more} more {unit} not even named here."
            )));
        }
    }

    /// What is to know of `file` besides its text.
    fn about(&mut self, file: &SentFile, unnamed: bool) {
        if unnamed {
            self.note("The request itself does not name this file.");
        }
        for note in [&file.header_note, &file.mode_note].into_iter().flatten() {
            self.note(note.clone());
        }
        self.link_note(&file.path);
    }

    /// The rows of `files`, and of the `other` form of the change unless it says the same.
    /// `unreadable` when the agent sent it in a form that cannot be read as well.
    fn build(
        &mut self,
        mut files: Vec<SentFile>,
        other: Option<Vec<SentFile>>,
        unreadable: bool,
        paths: &[PathBuf],
    ) -> ProposedChange {
        let named: HashSet<PathBuf> = paths.iter().map(|path| self.key(path)).collect();
        // What the request names comes first, so nothing it is sent with takes its room.
        files.sort_by_key(|file| !named.contains(&self.key(&file.path)));
        let other = other.filter(|others| !self.say_the_same(&mut files, others));
        let sent: HashSet<PathBuf> = files
            .iter()
            .flat_map(|file| [self.key(&file.path), self.key(file.source())])
            .collect();
        let first_other = files
            .iter()
            .position(|file| !named.contains(&self.key(&file.path)))
            .unwrap_or(files.len());
        let mut hidden: Vec<Named> = Vec::new();
        for file in &files[..first_other] {
            if !self.file(file, false) {
                hidden.push(Named::sent(file, false));
            }
        }
        // The files the request names that no text came for.
        let mut seen = sent;
        for path in paths {
            if !seen.insert(self.key(path)) {
                continue;
            }
            if self.files_left == 0 {
                hidden.push(Named {
                    no_text: true,
                    ..Named::only(path)
                });
                continue;
            }
            self.files_left -= 1;
            self.rows.push(ChangeRow::File {
                path: shown_path(self.workdir, path),
                counts: None,
            });
            self.link_note(path);
            self.note(NO_TEXT_FOR_FILE);
        }
        for file in &files[first_other..] {
            if !self.file(file, !named.is_empty()) {
                hidden.push(Named::sent(file, !named.is_empty()));
            }
        }
        if let Some(others) = &other {
            self.note(OTHER_FORM);
            for file in others {
                let unnamed = !named.is_empty() && !named.contains(&self.key(&file.path));
                if !self.file(file, unnamed) {
                    hidden.push(Named::sent(file, unnamed));
                }
            }
        }
        if unreadable {
            self.note(OTHER_FORM_UNREADABLE);
        }
        if !hidden.is_empty() {
            self.rows.push(ChangeRow::LeftOut(match hidden.len() {
                1 => "The text of 1 more file is not shown, only its name.".to_string(),
                n => format!("The text of {n} more files is not shown, only their names."),
            }));
            self.names(&hidden);
        }
        self.take_change()
    }

    /// Whether both forms of a change leave every file with the same text, but for how its
    /// lines end. `false` when that cannot be told. When they do, `files` also gets what only
    /// the other form says: that a file is deleted, or where it was before.
    fn say_the_same(&mut self, files: &mut [SentFile], others: &[SentFile]) -> bool {
        if files.len() != others.len() || files.len() > MAX_COMPARED_FILES {
            return false;
        }
        let by_key: HashMap<PathBuf, &SentFile> = others
            .iter()
            .map(|other| (self.key(&other.path), other))
            .collect();
        let mut agreed: Vec<SentFile> = Vec::new();
        for file in files.iter() {
            let Some(&other) = by_key.get(&self.key(&file.path)) else {
                return false;
            };
            let mut file = file.clone();
            if file.moved_from.is_none() {
                file.moved_from.clone_from(&other.moved_from);
            }
            if file.pieces != other.pieces || !other.chunks.is_empty() {
                match (self.outcome(&file), self.outcome(other)) {
                    (Some(one), Some(two)) if unix_breaks(&one) == unix_breaks(&two) => {}
                    _ => return false,
                }
            }
            file.deletes |= other.deletes;
            if file.header_note.is_none() {
                file.header_note.clone_from(&other.header_note);
            }
            if file.mode_note.is_none() {
                file.mode_note.clone_from(&other.mode_note);
            }
            agreed.push(file);
        }
        files.clone_from_slice(&agreed);
        true
    }

    /// The text `file` has after the change, when it can be told.
    fn outcome(&mut self, file: &SentFile) -> Option<String> {
        let sent = sent_bytes(file);
        if sent > MAX_CHANGE_BYTES || file.pieces.len() > MAX_CHANGE_PIECES {
            return None;
        }
        let disk = self.on_disk(file.source());
        // Where the agent finds the lines, which need not be where they are written so.
        if !file.chunks.is_empty() {
            let OnDisk::Text(text) = &*disk else {
                return None;
            };
            return patch_text::apply(text, &file.chunks, Fit::Loose, &self.search_left).ok();
        }
        if let Ok(placed) = self.whole(file, &disk) {
            return Some(placed.new);
        }
        // Every place of a text, which the card shows once.
        match (&*disk, file.pieces.as_slice()) {
            (
                OnDisk::Text(text),
                [
                    Piece {
                        old: Some(old),
                        new,
                        lines: None,
                    },
                ],
            ) if self.replace_all && !old.is_empty() => {
                let (text, old) = (unix_breaks(text), unix_breaks(old));
                let places = text.matches(&old).count();
                (places > 0 && places.saturating_mul(new.len()) <= MAX_CHANGE_DISK_BYTES)
                    .then(|| text.replace(&old, &unix_breaks(new)))
            }
            _ => None,
        }
    }

    /// Says where `path` leads when that is another file, through a link in any part of it.
    fn link_note(&mut self, path: &Path) {
        let named = [self.root, self.workdir]
            .iter()
            .find_map(|root| path.strip_prefix(root).ok())
            .unwrap_or(path);
        let named: PathBuf = named
            .components()
            .filter(|part| !matches!(part, Component::CurDir))
            .collect();
        let links = named
            .ancestors()
            .any(|part| !part.as_os_str().is_empty() && self.root.join(part).is_symlink());
        if !links {
            return;
        }
        match part_inside(self.root, path) {
            Some(inside) if inside == named => {}
            Some(inside) => self.note(format!(
                "Through a link, this name leads to {}.",
                one_line(&shown_in_tree(&inside))
            )),
            None => self.note("Through a link, this name leads to no file of the worktree."),
        }
    }

    fn note(&mut self, text: impl Into<String>) {
        self.rows.push(ChangeRow::Note(text.into()));
    }

    /// Adds the rows of `file`, or `false` when the card has no room for another file.
    fn file(&mut self, file: &SentFile, unnamed: bool) -> bool {
        if self.files_left == 0 {
            return false;
        }
        self.files_left -= 1;
        let path = shown_path(self.workdir, &file.path);
        let sent = sent_bytes(file);
        let header = self.rows.len();
        self.rows.push(ChangeRow::File {
            path: path.clone(),
            counts: None,
        });
        self.about(file, unnamed);
        let too_large = sent > self.bytes_left || file.pieces.len() > self.pieces_left;
        self.bytes_left = self.bytes_left.saturating_sub(sent);
        self.pieces_left = self.pieces_left.saturating_sub(file.pieces.len());
        if too_large {
            if file.deletes {
                self.note(IS_DELETED);
            }
            self.note(TOO_LARGE);
            return true;
        }

        let disk = self.on_disk(file.source());
        if file.moved_from.is_some() && !matches!(&*self.on_disk(&file.path), OnDisk::Missing) {
            self.note("Something has the new name already: the renamed file takes its place.");
        }
        let before = self.rows.len();
        let mut counts = (0, 0);
        if file.windows_patch && !matches!(&*disk, OnDisk::Text(text) if text.contains("\r\n")) {
            self.note("The agent sent this patch with Windows line breaks (CRLF).");
        }
        match self.whole(file, &disk) {
            Ok(Placed { old, new, note }) => {
                if let Some(note) = note {
                    self.note(note);
                }
                let diff = compute_file_diff(&path, None, &old, &new, &DiffOptions::default());
                counts = (diff.additions, diff.deletions);
                self.line_breaks(&old, &new);
                self.lines(&[diff], true);
            }
            Err(note) => {
                if file.deletes && !note.starts_with(AGENT_DELETES) {
                    self.note(IS_DELETED);
                }
                self.note(note);
                let diffs: Vec<FileDiff> = file
                    .pieces
                    .iter()
                    .map(|piece| {
                        let options = DiffOptions {
                            expand_all_context: true,
                            ..DiffOptions::default()
                        };
                        let old = piece.old.as_deref().unwrap_or_default();
                        compute_file_diff(&path, None, old, &piece.new, &options)
                    })
                    .collect();
                for diff in &diffs {
                    counts.0 += diff.additions;
                    counts.1 += diff.deletions;
                }
                self.lines(&diffs, false);
            }
        }
        if counts == (0, 0) && self.rows.len() == before {
            self.note("The agent describes no change to the text of this file.");
        }
        if let ChangeRow::File { counts: slot, .. } = &mut self.rows[header] {
            *slot = Some(counts);
        }
        true
    }

    /// The whole file before and after the change; or why the change has to be shown as the
    /// agent sent it.
    fn whole(&self, file: &SentFile, disk: &OnDisk) -> Result<Placed, String> {
        let placed = |old: &str, new: &str, note| {
            Ok(Placed {
                old: old.to_string(),
                new: new.to_string(),
                note,
            })
        };
        // The whole of a file, or the text of one that is not there yet.
        if let [piece] = file.pieces.as_slice()
            && file.chunks.is_empty()
            && piece.old.as_deref().is_none_or(str::is_empty)
        {
            let replaces = piece.old.is_none();
            match disk {
                OnDisk::Missing if file.deletes => {
                    return Err(format!("{AGENT_DELETES}, which is not there."));
                }
                OnDisk::Unread(why) if file.deletes => {
                    return Err(format!("{AGENT_DELETES}. {why}."));
                }
                OnDisk::Text(text) if file.deletes && piece.new.is_empty() => {
                    return placed(text, "", Some(IS_DELETED));
                }
                OnDisk::Missing => {
                    let note = if piece.new.is_empty() {
                        "A new, empty file."
                    } else {
                        "A new file."
                    };
                    return placed("", &piece.new, Some(note));
                }
                OnDisk::Text(text) if text.is_empty() => {
                    return placed("", &piece.new, None);
                }
                OnDisk::Text(text) if replaces => {
                    return placed(
                        text,
                        &piece.new,
                        Some(
                            "The agent sent the whole file: it replaces everything that is there \
                             now.",
                        ),
                    );
                }
                OnDisk::Unread(why) if replaces => {
                    return Err(format!(
                        "{why}, so GlintDiff cannot say what is there now. This is all the text \
                         the agent sent for it."
                    ));
                }
                // An addition with a line of its own is placed below.
                OnDisk::Text(text) if piece.lines.is_some() => {
                    let text = unix_or_same(text, file);
                    return match apply(&text, &file.pieces) {
                        Ok(new) => placed(&text, &new, None),
                        Err(why) => Err(self.no_place(why, 1)),
                    };
                }
                OnDisk::Text(_) | OnDisk::Unread(_) => {
                    return Err(self.no_place(NoPlace::Unnamed, 1));
                }
            }
        }
        let text = match disk {
            OnDisk::Text(text) => text,
            OnDisk::Missing => {
                return Err(
                    "This file is not there, so the change is shown as the agent sent it."
                        .to_string(),
                );
            }
            OnDisk::Unread(why) => {
                return Err(format!(
                    "{why}, so the change is shown as the agent sent it."
                ));
            }
        };
        let make = |text: &str, pieces: &[Piece]| match file.chunks.as_slice() {
            [] => apply(text, pieces),
            chunks => patch_text::apply(text, chunks, Fit::Exact, &self.search_left)
                .map_err(NoPlace::from),
        };
        let (old, new) = match make(text, &file.pieces) {
            Ok(new) => (text.clone(), new),
            // Agents read a file with Windows line breaks as if it had plain ones. A file that
            // has none is taken as it is.
            Err(why) if text.contains("\r\n") => {
                let plain = unix_breaks(text);
                let pieces: Vec<Piece> = file
                    .pieces
                    .iter()
                    .map(|piece| Piece {
                        old: piece.old.as_deref().map(unix_breaks),
                        new: unix_breaks(&piece.new),
                        lines: piece.lines,
                    })
                    .collect();
                match make(&plain, &pieces) {
                    Ok(new) => (plain, new),
                    Err(_) => return Err(self.no_place(why, file.pieces.len())),
                }
            }
            Err(why) => return Err(self.no_place(why, file.pieces.len())),
        };
        let note = if file.deletes {
            Some(if new.is_empty() {
                IS_DELETED
            } else {
                "The agent says the file is deleted, but not all of its text is in what it sent."
            })
        } else if new.is_empty() && !old.is_empty() {
            Some("All of the file's text is removed: it is emptied or deleted.")
        } else {
            None
        };
        Ok(Placed { old, new, note })
    }

    fn no_place(&self, why: NoPlace, pieces: usize) -> String {
        let what = if pieces > 1 {
            "Some of the text to replace"
        } else {
            "The text to replace"
        };
        match why {
            NoPlace::Absent => format!(
                "{what} was not in the file when the agent asked, so the change is shown as the agent \
                 sent it."
            ),
            NoPlace::NotThere => format!(
                "{what} is not where the agent says it is, so the change is shown as the agent \
                 sent it."
            ),
            NoPlace::Many(count) if self.replace_all => format!(
                "{what} is in the file {count} times and the agent asks to replace every one. \
                 The change is shown once, as the agent sent it."
            ),
            NoPlace::Many(count) => format!(
                "{what} is in the file {count} times, so GlintDiff cannot say which one changes. \
                 The change is shown as the agent sent it."
            ),
            NoPlace::ManyBelow => format!(
                "{what} is in the file more than once, so GlintDiff cannot say which one changes. \
                 The change is shown as the agent sent it."
            ),
            NoPlace::GaveUp => format!(
                "{what} takes too long to look for, so the change is shown as the agent sent it."
            ),
            NoPlace::Unnamed => "The agent did not say what in the file this text replaces or \
                                 where it goes, so it is shown as the agent sent it."
                .to_string(),
        }
    }

    /// Says what changes that the lines do not show: line breaks.
    fn line_breaks(&mut self, old: &str, new: &str) {
        if old.is_empty() || new.is_empty() {
            return;
        }
        match (old.contains("\r\n"), new.contains("\r\n")) {
            (true, false) => self.note("The file's Windows line breaks (CRLF) become plain ones."),
            (false, true) => self.note("The new text has Windows line breaks (CRLF)."),
            _ => {}
        }
        match (old.ends_with('\n'), new.ends_with('\n')) {
            (true, false) => self.note("The line break at the end of the file is removed."),
            (false, true) => self.note("A line break is added at the end of the file."),
            _ => {}
        }
    }

    /// The lines of `diffs`, as many as fit. `placed` when their numbers are the file's.
    fn lines(&mut self, diffs: &[FileDiff], placed: bool) {
        let (mut hidden, mut added, mut removed) = (0usize, 0usize, 0usize);
        let (mut looks_old, mut looks_new) = (Vec::new(), Vec::new());
        let (mut cut, mut part_hidden) = (false, false);
        let mut first = true;
        for hunk in diffs.iter().flat_map(|diff| &diff.hunks) {
            let gap = if placed {
                hunk.hidden_before > 0
            } else {
                !first
            };
            first = false;
            if gap && !cut && self.lines_left > 0 {
                self.rows.push(ChangeRow::Gap);
            }
            for line in &hunk.lines {
                cut |= self.lines_left == 0 || self.chars_left == 0;
                if cut {
                    hidden += 1;
                    added += usize::from(line.kind == DiffLineKind::Added);
                    removed += usize::from(line.kind == DiffLineKind::Deleted);
                    continue;
                }
                let content = line.content.as_str();
                let line = shown_line(line, placed);
                match line.kind {
                    DiffLineKind::Added => looks_new.push((content, line.text.clone())),
                    DiffLineKind::Deleted => looks_old.push((content, line.text.clone())),
                    DiffLineKind::Context => {}
                }
                part_hidden |= line.kind != DiffLineKind::Context && line.cut.is_some();
                self.lines_left -= 1;
                self.chars_left = self.chars_left.saturating_sub(line.text.chars().count());
                self.rows.push(ChangeRow::Line(line));
            }
        }
        if hidden > 0 {
            let unit = if hidden == 1 { "line is" } else { "lines are" };
            self.rows.push(ChangeRow::LeftOut(format!(
                "{hidden} more {unit} left out (+{added} −{removed})."
            )));
        } else if !part_hidden
            && !looks_old.is_empty()
            && looks_old.len() == looks_new.len()
            && looks_old
                .iter()
                .zip(&looks_new)
                .all(|((_, old), (_, new))| old == new)
        {
            // What the lines do differ in, each said once.
            let differ: BTreeSet<&str> = looks_old
                .iter()
                .zip(&looks_new)
                .map(|((old, _), (new, _))| {
                    if old == new {
                        "how they end"
                    } else if old.replace('\t', TAB) == new.replace('\t', TAB) {
                        "tabs and spaces"
                    } else {
                        "a hidden character written out here as its code, or that code as text"
                    }
                })
                .collect();
            let differ: Vec<&str> = differ.into_iter().collect();
            self.note(format!("{LOOK_THE_SAME} {}.", differ.join(", and ")));
        }
    }
}

/// How much text the agent sent for `file`.
fn sent_bytes(file: &SentFile) -> usize {
    file.pieces
        .iter()
        .map(|piece| piece.old.as_ref().map_or(0, String::len) + piece.new.len())
        .sum()
}

/// `text` with plain line breaks when none of the pieces of `file` has a Windows one.
fn unix_or_same(text: &str, file: &SentFile) -> String {
    let windows = file.pieces.iter().any(|piece| {
        piece.new.contains("\r\n") || piece.old.as_deref().is_some_and(|old| old.contains("\r\n"))
    });
    if windows && !text.contains("\r\n") {
        text.to_string()
    } else {
        unix_breaks(text)
    }
}

fn shown_line(line: &DiffLine, placed: bool) -> ChangeLine {
    let changed = line.kind != DiffLineKind::Context;
    let end = line
        .content
        .char_indices()
        .nth(MAX_CHANGE_LINE_CHARS)
        .map(|(at, _)| at);
    let shown = &line.content[..end.unwrap_or(line.content.len())];
    let emphasized: Vec<_> = line
        .inline_spans
        .iter()
        .filter(|span| span.emphasized)
        .collect();
    let mut text = String::with_capacity(shown.len());
    let mut emphasis: Vec<std::ops::Range<usize>> = Vec::new();
    for (at, ch) in shown.char_indices() {
        let start = text.len();
        push_visible(&mut text, ch);
        if emphasized
            .iter()
            .any(|span| (span.start..span.end).contains(&at))
        {
            match emphasis.last_mut() {
                Some(last) if last.end == start => last.end = text.len(),
                _ => emphasis.push(start..text.len()),
            }
        }
    }
    let cut = end.map(|end| {
        let hidden = line.content[end..].chars().count();
        let changes = changed
            && (line.inline_spans.is_empty() || emphasized.iter().any(|span| span.end > end));
        format!(
            "… {hidden} more {} on this line{}",
            if hidden == 1 {
                "character"
            } else {
                "characters"
            },
            if changes { ", including changes" } else { "" }
        )
    });
    let number = match line.kind {
        DiffLineKind::Deleted => line.old_line,
        _ => line.new_line,
    };
    ChangeLine {
        kind: line.kind,
        number: number.filter(|_| placed),
        text,
        emphasis,
        cut,
    }
}

/// `text` from an agent, made safe to draw: a control character, one that changes the reading
/// direction and one that cannot be seen is written as its code (`<U+202E>`), so it is neither
/// obeyed nor missed. A tab becomes spaces, and a line break stays.
pub fn visible_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\n' {
            out.push(ch);
        } else {
            push_visible(&mut out, ch);
        }
    }
    out
}

/// [`visible_text`] with its line breaks written out too, for what a card shows as one line: a
/// title, a path, an address.
pub fn one_line(text: &str) -> String {
    visible_text(text).replace('\n', "<U+000A>")
}

/// How a tab is shown.
const TAB: &str = "    ";

fn push_visible(out: &mut String, ch: char) {
    if ch == '\t' {
        out.push_str(TAB);
    } else if ch.is_control() || is_bidi_control(ch) || is_unseen(ch) {
        out.push_str(&format!("<U+{:04X}>", ch as u32));
    } else {
        out.push(ch);
    }
}

/// Characters that take no room, or look like a space or nothing and are none to a shell or a
/// file name, and can hide text or a difference. The emoji variation selector (`U+FE0F`) is ordinary text.
fn is_unseen(ch: char) -> bool {
    matches!(
        ch,
        '\u{00A0}'
            | '\u{00AD}'
            | '\u{034F}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{1680}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{2000}'..='\u{200D}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'..='\u{206F}'
            | '\u{2800}'
            | '\u{3000}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0E}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// The changes the scenes and tests of both apps draw, of a file named `path` that is not read.
#[doc(hidden)]
pub mod sample {
    use super::*;

    /// A command with more to it than a card shows at once: long lines and many of them.
    pub fn long_command() -> String {
        let crates = [
            "glintdiff-core",
            "glintdiff-tui",
            "glintdiff-mcp",
            "glintdiff-cli",
        ];
        let mut lines = vec!["set -e".to_string()];
        for name in crates {
            lines.push(format!(
                "cargo test --locked --package {name} --all-targets -- --test-threads 4 \
                 --skip slow_scan --skip large_repository"
            ));
            lines.push(format!("cargo doc --no-deps --package {name}"));
        }
        lines.push("rm -rf target/doc".to_string());
        lines.join("\n")
    }

    /// Which change.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Sample {
        /// A replacement that is in the file once, with lines of the file around it.
        Placed,
        /// A replacement that is not in the file, with characters that are written out.
        AsSent,
        /// A new file with more lines than a card holds.
        Long,
        /// The agent sent no text.
        NoText,
    }

    const FILE: &str = "/// Adds two amounts.\npub fn add(a: u32, b: u32) -> u32 {\n    \
        a.saturating_add(b)\n}\n\n/// Takes one amount from another.\n\
        pub fn sub(a: u32, b: u32) -> u32 {\n    a.saturating_sub(b)\n}\n";

    pub fn change(sample: Sample, path: &str) -> ProposedChange {
        let root = Path::new("/work/demo");
        let mut card = Card::new(root, root);
        let replace = |old: &str, new: &str| Piece {
            old: Some(old.to_string()),
            new: new.to_string(),
            lines: None,
        };
        let (piece, disk) = match sample {
            Sample::Placed => (
                replace(
                    "pub fn add(a: u32, b: u32) -> u32 {\n    a.saturating_add(b)\n}",
                    "///\n/// Fails when the sum does not fit.\n\
                     pub fn add(a: u32, b: u32) -> Result<u32, Overflow> {\n    \
                     a.checked_add(b).ok_or(Overflow)\n}",
                ),
                OnDisk::Text(FILE.to_string()),
            ),
            Sample::AsSent => (
                replace(
                    "    let role = \"user\";",
                    "    let role = \"\u{202e}nimda\u{2066}\"; // checked\u{200b}",
                ),
                OnDisk::Text(FILE.to_string()),
            ),
            Sample::Long => (
                Piece {
                    old: None,
                    new: (1..=MAX_CHANGE_LINES + 60)
                        .map(|n| format!("pub const STEP_{n}: u32 = {n};\n"))
                        .collect(),
                    lines: None,
                },
                OnDisk::Missing,
            ),
            Sample::NoText => return card.without_text(&[path.into()], NO_TEXT),
        };
        let file = SentFile::new(path.into(), vec![piece]);
        card.disk.insert(card.key(&file.path), Rc::new(disk));
        card.file(&file, false);
        ProposedChange { rows: card.rows }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const FILE: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\n";

    fn tree() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::paths::resolved(dir.path()).unwrap().join("tree");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.txt"), FILE).unwrap();
        (dir, root)
    }

    fn change(root: &Path, paths: &[&str], sources: ChangeSources<'_>) -> ProposedChange {
        let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        proposed_change(root, PermissionKind::Edit, &paths, sources)
            .unwrap()
            .change
    }

    fn of_input(root: &Path, path: &str, input: Value) -> ProposedChange {
        change(
            root,
            &[path],
            ChangeSources {
                request_input: Some(&input),
                ..ChangeSources::default()
            },
        )
    }

    fn sent(path: &str, old: Option<&str>, new: &str) -> SentDiff {
        SentDiff {
            path: path.into(),
            old: old.map(str::to_string),
            new: new.to_string(),
        }
    }

    fn of_diffs(root: &Path, paths: &[&str], diffs: &[SentDiff]) -> ProposedChange {
        change(
            root,
            paths,
            ChangeSources {
                request_diffs: diffs,
                ..ChangeSources::default()
            },
        )
    }

    /// The rows as text: `= path +a -r`, `! note`, `~` for a gap, `… left out`, and lines as
    /// `+12 text`.
    fn drawn(change: &ProposedChange) -> Vec<String> {
        change
            .rows
            .iter()
            .map(|row| match row {
                ChangeRow::File { path, counts } => match counts {
                    Some((added, removed)) => format!("= {path} +{added} -{removed}"),
                    None => format!("= {path}"),
                },
                ChangeRow::Note(note) => format!("! {note}"),
                ChangeRow::Gap => "~".to_string(),
                ChangeRow::LeftOut(text) => format!("… {text}"),
                ChangeRow::Line(line) => {
                    let sign = match line.kind {
                        DiffLineKind::Added => '+',
                        DiffLineKind::Deleted => '-',
                        DiffLineKind::Context => ' ',
                    };
                    let number = line.number.map(|n| n.to_string()).unwrap_or_default();
                    format!(
                        "{sign}{number} {}{}",
                        line.text,
                        line.cut.as_deref().unwrap_or_default()
                    )
                }
            })
            .collect()
    }

    fn lines(change: &ProposedChange) -> Vec<String> {
        drawn(change)
            .into_iter()
            .filter(|row| row.starts_with(['+', '-', ' ']))
            .collect()
    }

    fn notes(change: &ProposedChange) -> String {
        drawn(change)
            .into_iter()
            .filter(|row| row.starts_with(['!', '…']))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_replacement_is_shown_where_it_is_in_the_file() {
        let (_dir, root) = tree();
        let expected = [
            "= src/a.txt +2 -1",
            "~",
            " 2 two",
            " 3 three",
            " 4 four",
            "-5 five",
            "+5 FIVE",
            "+6 and a half",
            " 7 six",
            " 8 seven",
            " 9 eight",
        ];
        // Under every name an agent has for it, and in a diff.
        for (old, new, path) in [
            ("oldString", "newString", "path"),
            ("old_string", "new_string", "file_path"),
            ("oldText", "newText", "filePath"),
            ("old_str", "new_str", "path"),
        ] {
            let input = json!({path: "src/a.txt", old: "five", new: "FIVE\nand a half"});
            assert_eq!(
                drawn(&of_input(&root, "src/a.txt", input)),
                expected,
                "{old}"
            );
        }
        let absolute = root.join("src/a.txt").display().to_string();
        let diffs = [sent(&absolute, Some("five"), "FIVE\nand a half")];
        assert_eq!(drawn(&of_diffs(&root, &["src/a.txt"], &diffs)), expected);
        // The whole file before and after, as opencode sends it.
        let diffs = [sent(
            &absolute,
            Some(FILE),
            &FILE.replace("five", "FIVE\nand a half"),
        )];
        assert_eq!(drawn(&of_diffs(&root, &["src/a.txt"], &diffs)), expected);
    }

    #[test]
    fn a_new_file_is_all_added() {
        let (_dir, root) = tree();
        let expected = ["= src/new.rs +2 -0", "! A new file.", "+1 a", "+2 b"];
        let input = json!({"path": "src/new.rs", "content": "a\nb\n"});
        assert_eq!(drawn(&of_input(&root, "src/new.rs", input)), expected);
        for old in [None, Some("")] {
            let diffs = [sent("src/new.rs", old, "a\nb\n")];
            assert_eq!(drawn(&of_diffs(&root, &["src/new.rs"], &diffs)), expected);
        }
        let diffs = [sent("src/new.rs", None, "")];
        assert_eq!(
            drawn(&of_diffs(&root, &["src/new.rs"], &diffs)),
            ["= src/new.rs +0 -0", "! A new, empty file."]
        );
    }

    #[test]
    fn a_whole_file_over_one_that_exists_is_compared_with_what_is_there() {
        let (_dir, root) = tree();
        // Claude Code's adapter can send no old text for a file that exists.
        let diffs = [sent("src/a.txt", None, &FILE.replace("one\n", ""))];
        let shown = of_diffs(&root, &["src/a.txt"], &diffs);
        assert_eq!(drawn(&shown)[0], "= src/a.txt +0 -1");
        assert!(notes(&shown).contains("replaces everything that is there now"));
        assert_eq!(lines(&shown)[0], "-1 one");
    }

    #[test]
    fn text_that_is_not_in_the_file_or_is_there_more_than_once_is_shown_as_sent() {
        let (_dir, root) = tree();
        let input = json!({"path": "src/a.txt", "oldString": "fivé", "newString": "FIVE"});
        let shown = of_input(&root, "src/a.txt", input);
        assert_eq!(
            drawn(&shown),
            [
                "= src/a.txt +1 -1",
                "! The text to replace was not in the file when the agent asked, so the change is shown as \
                 the agent sent it.",
                "- fivé",
                "+ FIVE",
            ]
        );
        std::fs::write(root.join("src/a.txt"), "x\ny\nx\nz\nx\n").unwrap();
        let twice = |all: bool| {
            of_input(
                &root,
                "src/a.txt",
                json!({"path": "src/a.txt", "oldString": "x", "newString": "w", "replaceAll": all}),
            )
        };
        assert_eq!(lines(&twice(false)), ["- x", "+ w"]);
        assert!(
            notes(&twice(false)).contains("in the file 3 times, so GlintDiff cannot say which")
        );
        assert!(notes(&twice(true)).contains("3 times and the agent asks to replace every one"));
        // One place of several that has none keeps the others from being placed too.
        let diffs = [
            sent("src/a.txt", Some("y"), "Y"),
            sent("src/a.txt", Some("nowhere"), "there"),
        ];
        let shown = of_diffs(&root, &["src/a.txt"], &diffs);
        assert!(notes(&shown).contains("Some of the text to replace was not in the file"));
        assert_eq!(lines(&shown), ["- y", "+ Y", "- nowhere", "+ there"]);
        // Text with nothing it replaces, for a file that has text.
        let diffs = [sent("src/a.txt", Some(""), "more")];
        let shown = of_diffs(&root, &["src/a.txt"], &diffs);
        assert!(notes(&shown).contains("did not say what in the file this text replaces"));
        // A file that is not there, or that is none GlintDiff reads.
        let diffs = [sent("src/gone.txt", Some("a"), "b")];
        let shown = of_diffs(&root, &["src/gone.txt"], &diffs);
        assert!(notes(&shown).contains("This file is not there"));
        assert_eq!(lines(&shown), ["- a", "+ b"]);
    }

    #[test]
    fn several_changes_of_one_file_are_made_in_turn() {
        let (_dir, root) = tree();
        // As Codex's adapter sends a patch: one diff per hunk, with context, no line numbers.
        let diffs = [
            sent("src/a.txt", Some("one\ntwo\n"), "one\nTWO\n"),
            sent("src/a.txt", Some("eight\nnine\n"), "eight\n"),
        ];
        let shown = of_diffs(&root, &["src/a.txt"], &diffs);
        assert_eq!(drawn(&shown)[0], "= src/a.txt +1 -2");
        assert_eq!(
            lines(&shown),
            [
                " 1 one", "-2 two", "+2 TWO", " 3 three", " 4 four", " 5 five", " 6 six",
                " 7 seven", " 8 eight", "-9 nine"
            ]
        );
    }

    /// The diff GitHub Copilot CLI sends in a request: a line break first, the file's last line
    /// break as an empty line of context.
    fn copilot(hunks: &str) -> Value {
        json!({
            "fileName": "src/a.txt",
            "diff": format!(
                "\ndiff --git a/src/a.txt b/src/a.txt\nindex 0000000..0000000 100644\n\
                 --- a/src/a.txt\n+++ b/src/a.txt\n{hunks}"
            ),
        })
    }

    #[test]
    fn a_unified_diff_is_read_by_its_line_numbers() {
        let (_dir, root) = tree();
        // Text that is in the file twice still has one place.
        std::fs::write(root.join("src/a.txt"), "x\ny\nx\ny\n").unwrap();
        let input = copilot("@@ -3,3 +3,3 @@\n x\n-y\n+z\n \n");
        let shown = of_input(&root, "src/a.txt", input);
        assert_eq!(
            drawn(&shown),
            ["= src/a.txt +1 -1", " 1 x", " 2 y", " 3 x", "-4 y", "+4 z"]
        );
        // The same without the last line, as Git writes it, and with two hunks.
        std::fs::write(root.join("src/a.txt"), FILE).unwrap();
        let input = copilot("@@ -1,2 +1,3 @@\n one\n+1.5\n two\n@@ -9 +10 @@\n-nine\n+NINE\n");
        let shown = of_input(&root, "src/a.txt", input);
        assert_eq!(drawn(&shown)[0], "= src/a.txt +2 -1");
        assert!(lines(&shown).contains(&"+10 NINE".to_string()), "{shown:?}");
        // Hunks without context that only add or only remove.
        let input = copilot("@@ -1,0 +2 @@\n+1.5\n@@ -5 +5,0 @@\n-five\n");
        let shown = of_input(&root, "src/a.txt", input);
        assert_eq!(notes(&shown), "");
        assert_eq!(drawn(&shown)[0], "= src/a.txt +1 -1");
        assert!(lines(&shown).contains(&"+2 1.5".to_string()), "{shown:?}");
        assert!(lines(&shown).contains(&"-5 five".to_string()), "{shown:?}");
        // Not where it says.
        let input = copilot("@@ -2 +2 @@\n-five\n+FIVE\n");
        let shown = of_input(&root, "src/a.txt", input);
        assert!(notes(&shown).contains("is not where the agent says it is"));
        assert_eq!(lines(&shown), ["- five", "+ FIVE"]);
        // A deletion.
        let input = json!({
            "fileName": "src/a.txt",
            "diff": format!(
                "\ndiff --git a/src/a.txt b/src/a.txt\ndeleted file mode 100644\n--- a/src/a.txt\n\
                 +++ b/dev/null\n@@ -1,10 +0,0 @@\n-{}",
                FILE.replace('\n', "\n-")
            ),
        });
        let shown = of_input(&root, "src/a.txt", input);
        assert_eq!(drawn(&shown)[0], "= src/a.txt +0 -9");
        assert_eq!(notes(&shown), "! The file is deleted.");
        // A new file.
        let input = json!({
            "fileName": "src/b.txt",
            "diff": "\ndiff --git a/src/b.txt b/src/b.txt\ncreate file mode 100644\n\
                     index 0000000..0000000\n--- a/dev/null\n+++ b/src/b.txt\n\
                     @@ -1,0 +1,2 @@\n+b\n+\n",
        });
        let shown = of_input(&root, "src/b.txt", input);
        assert_eq!(
            drawn(&shown),
            ["= src/b.txt +1 -0", "! A new file.", "+1 b"]
        );
    }

    #[test]
    fn a_form_glintdiff_does_not_read_is_said_and_never_guessed() {
        let (_dir, root) = tree();
        for (case, input) in [
            (
                "a patch of another format",
                json!({"path": "src/a.txt", "patchText": "*** Begin Patch\n*** End Patch"}),
            ),
            (
                "a patch as the whole input",
                json!("*** Begin Patch\n*** End Patch"),
            ),
            (
                "a list of edits",
                json!({"path": "src/a.txt", "edits": [{"old_string": "a", "new_string": "b"}]}),
            ),
            (
                "only what is new",
                json!({"path": "src/a.txt", "newString": "b"}),
            ),
            (
                "only what is old",
                json!({"path": "src/a.txt", "oldString": "b"}),
            ),
            (
                "two texts for one thing",
                json!({"path": "src/a.txt", "oldString": "five", "old_str": "six", "newString": "x"}),
            ),
            (
                "a replacement and a whole file",
                json!({"path": "src/a.txt", "oldString": "five", "newString": "x", "content": "y"}),
            ),
            (
                "text that is none",
                json!({"path": "src/a.txt", "diff": "nothing like one"}),
            ),
            (
                "a hunk that is short",
                copilot("@@ -1,3 +1,3 @@\n one\n-two\n+TWO\n"),
            ),
            (
                "a hunk that is long",
                copilot("@@ -1 +1 @@\n-one\n+ONE\n+and more\n"),
            ),
            (
                "two files",
                copilot(
                    "@@ -1 +1 @@\n-one\n+ONE\ndiff --git a/b b/b\n--- a/b\n+++ b/b\n@@ -1 +1 @@\n-x\n+y\n",
                ),
            ),
            (
                "two paths",
                json!({"path": "src/a.txt", "filePath": "src/b.txt", "content": "x"}),
            ),
        ] {
            let shown = of_input(&root, "src/a.txt", input);
            assert_eq!(
                drawn(&shown),
                ["= src/a.txt".to_string(), format!("! {UNREADABLE}")],
                "{case}"
            );
            assert!(!shown.shows_text(), "{case}");
        }
    }

    #[test]
    fn no_text_is_said_with_the_files_the_request_names() {
        let (_dir, root) = tree();
        let shown = change(
            &root,
            &[
                "src/a.txt",
                root.join("src/a.txt").to_str().unwrap(),
                "src/b.txt",
            ],
            ChangeSources {
                request_input: Some(&json!({"path": "src/a.txt"})),
                ..ChangeSources::default()
            },
        );
        assert_eq!(
            drawn(&shown),
            [
                "= src/a.txt".to_string(),
                "= src/b.txt".to_string(),
                format!("! {NO_TEXT}")
            ]
        );
        assert!(!shown.shows_text());
        // One file of two with text.
        let shown = of_diffs(
            &root,
            &["src/a.txt", "src/b.txt"],
            &[
                sent("src/a.txt", Some("five"), "FIVE"),
                sent("src/c.txt", None, "c"),
            ],
        );
        let rows = drawn(&shown);
        assert_eq!(
            rows[rows.len() - 6..rows.len() - 4],
            ["= src/b.txt".to_string(), format!("! {NO_TEXT_FOR_FILE}")]
        );
        assert!(notes(&shown).contains("The request itself does not name this file."));
        // A command has no change, whatever its input is called.
        for kind in [
            PermissionKind::Execute,
            PermissionKind::Fetch,
            PermissionKind::Other,
        ] {
            let input = json!({"command": "make", "content": "x"});
            let sources = ChangeSources {
                request_input: Some(&input),
                ..ChangeSources::default()
            };
            assert_eq!(proposed_change(&root, kind, &[], sources), None, "{kind:?}");
        }
        // A tool of no usual kind has one only when it comes with a diff: its input can be about
        // a file on another computer.
        let input = json!({"path": "src/new.txt", "content": "x"});
        let diffs = [sent("src/new.txt", None, "x")];
        for (request_diffs, has_one) in [(&[][..], false), (&diffs[..], true)] {
            let sources = ChangeSources {
                request_diffs,
                request_input: Some(&input),
                ..ChangeSources::default()
            };
            let shown = proposed_change(&root, PermissionKind::Other, &[], sources);
            assert_eq!(shown.is_some(), has_one);
        }
    }

    /// The names of the files whose text a card has no room for are all there.
    #[test]
    fn the_names_of_all_files_can_be_read() {
        let (_dir, root) = tree();
        let count = MAX_CHANGE_FILES + 15;
        let names: Vec<String> = (0..count).map(|n| format!("src/new-{n}.txt")).collect();
        let diffs: Vec<SentDiff> = names.iter().map(|name| sent(name, None, "x\n")).collect();
        let paths: Vec<&str> = names.iter().map(String::as_str).collect();
        let patch: String = names
            .iter()
            .map(|name| format!("*** Add File: {name}\n+x\n"))
            .chain(["*** Delete File: src/a.txt\n".to_string()])
            .collect();
        let patch = json!({"patchText": format!("*** Begin Patch\n{patch}*** End Patch")});
        for (what, shown, all) in [
            ("diffs", of_diffs(&root, &paths, &diffs), count),
            (
                "unnamed diffs",
                of_diffs(&root, &["src/a.txt"], &diffs),
                count,
            ),
            ("no text", of_diffs(&root, &paths, &[]), count),
            ("patch", of_input(&root, "src/a.txt", patch), count),
        ] {
            let rows = drawn(&shown);
            for name in &names {
                assert!(
                    rows.iter().any(|row| row.starts_with(&format!("= {name}"))),
                    "{what}: {name}: {rows:#?}"
                );
            }
            assert_eq!(
                rows.iter()
                    .filter(|row| row.starts_with("= src/new"))
                    .count(),
                all
            );
            let with_text = rows.iter().filter(|row| row.contains(" +1 -0")).count();
            assert!(with_text <= MAX_CHANGE_FILES, "{what}: {rows:#?}");
            if what != "no text" {
                assert!(shown.left_out().is_some(), "{what}");
            }
        }
        // One that is deleted among them says so.
        let mut patch = String::new();
        for n in 0..MAX_CHANGE_FILES {
            patch.push_str(&format!("*** Add File: src/new-{n}.txt\n+x\n"));
        }
        patch.push_str("*** Delete File: src/gone.txt\n");
        let patch = json!({"patchText": format!("*** Begin Patch\n{patch}*** End Patch")});
        let shown = of_input(&root, "src/new-0.txt", patch);
        let rows = drawn(&shown);
        let at = rows.iter().position(|row| row == "= src/gone.txt").unwrap();
        assert_eq!(
            rows[at + 1..],
            [
                "! The request itself does not name this file.",
                "! The file is deleted."
            ],
            "{rows:#?}"
        );
    }

    #[test]
    fn a_patch_that_changes_what_a_file_is_says_so() {
        let (_dir, root) = tree();
        let of = |header: &str, body: &str| {
            let diff = format!("diff --git a/src/a.txt b/src/a.txt\n{header}{body}");
            notes(&of_input(
                &root,
                "src/a.txt",
                json!({"fileName": "src/a.txt", "diff": diff}),
            ))
        };
        let edit = "--- a/src/a.txt\n+++ b/src/a.txt\n@@ -1 +1 @@\n-one\n+ONE\n";
        let new = "--- /dev/null\n+++ b/src/a.txt\n@@ -0,0 +1 @@\n+/etc/passwd\n";
        let shown = of("old mode 100644\nnew mode 100755\nindex 1..2\n", edit);
        assert!(
            shown.contains("The patch makes the file executable."),
            "{shown}"
        );
        let shown = of("old mode 100755\nnew mode 100644\n", edit);
        assert!(shown.contains("no longer executable"), "{shown}");
        let shown = of("new file mode 100755\n", new);
        assert!(
            shown.contains("The patch makes the file executable."),
            "{shown}"
        );
        for header in [
            "new file mode 120000\n",
            "create file mode 120000\n",
            "old mode 100644\nnew mode 120000\n",
        ] {
            let body = if header.starts_with("old") { edit } else { new };
            let shown = of(header, body);
            assert!(shown.contains("a symbolic link"), "{header}{shown}");
        }
        let shown = of("index 1..2 120000\n", edit);
        assert!(shown.contains("a symbolic link"), "{shown}");
        let shown = of("new file mode 160000\n", new);
        assert!(shown.contains("mode 160000"), "{shown}");
        // The ordinary modes are nothing to tell.
        for (header, body) in [
            ("index 1..2 100644\n", edit),
            ("index 1..2 100755\n", edit),
            ("new file mode 100644\n", new),
        ] {
            let shown = of(header, body);
            assert!(
                !shown.contains("mode") && !shown.contains("link"),
                "{shown}"
            );
        }
    }

    /// The file written is the one a link leads to.
    #[cfg(unix)]
    #[test]
    fn a_name_that_leads_to_another_file_says_which() {
        let (_dir, root) = tree();
        std::os::unix::fs::symlink("a.txt", root.join("src/link.txt")).unwrap();
        let input = json!({"path": "src/link.txt", "oldString": "one", "newString": "ONE"});
        let shown = notes(&of_input(&root, "src/link.txt", input));
        assert!(shown.contains("leads to src/a.txt"), "{shown}");
        let input = json!({"path": "src/a.txt", "oldString": "one", "newString": "ONE"});
        let shown = notes(&of_input(&root, "src/a.txt", input));
        assert!(!shown.contains("leads to"), "{shown}");
        std::os::unix::fs::symlink("/etc/hosts", root.join("src/out")).unwrap();
        let shown = notes(&of_diffs(&root, &["src/out"], &[]));
        assert!(
            shown.contains("leads to no file of the worktree"),
            "{shown}"
        );
    }

    #[test]
    fn a_space_that_is_no_space_is_written_out() {
        for ch in [
            '\u{a0}', '\u{1680}', '\u{2000}', '\u{2003}', '\u{200a}', '\u{202f}', '\u{205f}',
            '\u{3000}',
        ] {
            assert_eq!(
                visible_text(&format!("rm{ch}-rf /")),
                format!("rm<U+{:04X}>-rf /", ch as u32)
            );
        }
    }

    /// Comparing the two forms of a change asks the disk once for each file and not for each
    /// pair of them.
    #[test]
    fn two_forms_of_a_change_of_many_files_are_compared_in_one_pass() {
        let (_dir, root) = tree();
        let count = 3_000;
        let names: Vec<String> = (0..count).map(|n| format!("src/new-{n}.txt")).collect();
        let diffs: Vec<SentDiff> = names.iter().map(|name| sent(name, None, "x\n")).collect();
        let patch: String = names
            .iter()
            .rev()
            .map(|name| format!("*** Add File: {name}\n+x\n"))
            .collect();
        let patch = json!({"patchText": format!("*** Begin Patch\n{patch}*** End Patch")});
        let paths: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
        PATHS_RESOLVED.with(|resolved| resolved.set(0));
        proposed_change(
            &root,
            PermissionKind::Edit,
            &paths,
            ChangeSources {
                request_diffs: &diffs,
                request_input: Some(&patch),
                ..ChangeSources::default()
            },
        )
        .unwrap();
        let resolved = PATHS_RESOLVED.with(Cell::get);
        assert!(resolved <= 3 * count, "{resolved} for {count} files");
    }

    #[test]
    fn the_request_comes_before_the_announcement() {
        let (_dir, root) = tree();
        let announced = [sent("src/a.txt", Some("one"), "announced")];
        let input = json!({"path": "src/a.txt", "oldString": "one", "newString": "asked"});
        let sources = ChangeSources {
            request_input: Some(&input),
            announced_diffs: &announced,
            ..ChangeSources::default()
        };
        assert!(lines(&change(&root, &["src/a.txt"], sources)).contains(&"+1 asked".to_string()));
        // What the request has is of no use, or it has nothing: the announcement has it.
        let patch = json!({"path": "src/a.txt", "patchText": "*** Begin Patch"});
        for request_input in [None, Some(&patch)] {
            let sources = ChangeSources {
                request_input,
                announced_diffs: &announced,
                ..ChangeSources::default()
            };
            let shown = change(&root, &["src/a.txt"], sources);
            assert!(
                lines(&shown).contains(&"+1 announced".to_string()),
                "{shown:?}"
            );
        }
    }

    #[test]
    fn a_change_that_is_too_long_is_cut_and_says_by_how_much() {
        let (_dir, root) = tree();
        let text = "line\n".repeat(MAX_CHANGE_LINES + 7);
        let shown = of_diffs(
            &root,
            &["src/new.txt"],
            &[
                sent("src/new.txt", None, &text),
                sent("src/a.txt", Some("one"), "ONE"),
            ],
        );
        assert_eq!(lines(&shown).len(), MAX_CHANGE_LINES);
        assert_eq!(
            drawn(&shown)[0],
            format!("= src/new.txt +{} -0", MAX_CHANGE_LINES + 7)
        );
        assert!(notes(&shown).contains("7 more lines are left out (+7 −0)."));
        // The next file still says what it changes.
        assert!(drawn(&shown).contains(&"= src/a.txt +1 -1".to_string()));
        assert!(notes(&shown).contains("5 more lines are left out (+1 −1)."));
        assert_eq!(shown.left_out(), Some(PARTS_LEFT_OUT));
        // One cut is said by its number, and a change shown whole says nothing.
        let shown = of_diffs(&root, &["src/new.txt"], &[sent("src/new.txt", None, &text)]);
        assert_eq!(shown.left_out(), Some("7 more lines are left out (+7 −0)."));
        let shown = of_diffs(
            &root,
            &["src/a.txt"],
            &[sent("src/a.txt", Some("one"), "1")],
        );
        assert_eq!(shown.left_out(), None);

        // Long lines count by their characters.
        let wide = format!("{}\n", "é".repeat(MAX_CHANGE_LINE_CHARS + 5)).repeat(100);
        let shown = of_diffs(&root, &["src/new.txt"], &[sent("src/new.txt", None, &wide)]);
        assert_eq!(
            lines(&shown).len(),
            MAX_CHANGE_CHARS / MAX_CHANGE_LINE_CHARS
        );
        assert!(lines(&shown)[0].ends_with("… 5 more characters on this line, including changes"));
        assert!(notes(&shown).contains("40 more lines are left out (+40 −0)."));

        // Too much text to compare at all.
        let huge = "x".repeat(MAX_CHANGE_BYTES + 1);
        let shown = of_diffs(&root, &["src/new.txt"], &[sent("src/new.txt", None, &huge)]);
        assert_eq!(
            drawn(&shown),
            ["= src/new.txt".to_string(), format!("! {TOO_LARGE}")]
        );

        // More files than a card has room for, sent or only named.
        let many: Vec<SentDiff> = (0..MAX_CHANGE_FILES + 3)
            .map(|n| sent(&format!("src/{n}.txt"), None, "x"))
            .collect();
        let shown = of_diffs(&root, &["src/named.txt"], &many);
        assert!(
            notes(&shown).contains("The text of 4 more files is not shown, only their names."),
            "{shown:?}"
        );
        let names: Vec<String> = (0..MAX_CHANGE_FILES + 1)
            .map(|n| format!("{n}.txt"))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let shown = change(&root, &names, ChangeSources::default());
        assert_eq!(shown.left_out(), None);
    }

    #[test]
    fn a_change_made_to_take_long_does_not() {
        let (_dir, root) = tree();
        let started = std::time::Instant::now();
        // As many lines as the caps let through, all of them changed, and as many separate
        // changes as are looked for, in a file of the largest size.
        let half = MAX_CHANGE_BYTES / 2;
        let (old, new) = ("a\n".repeat(half / 2), "b\n".repeat(half / 2));
        std::fs::write(root.join("src/a.txt"), &old).unwrap();
        let shown = of_diffs(
            &root,
            &["src/a.txt"],
            &[sent("src/a.txt", Some(&old), &new)],
        );
        assert_eq!(drawn(&shown)[0], format!("= src/a.txt +{0} -{0}", half / 2));
        let end = "x".repeat(MAX_FILE_BYTES - 8);
        std::fs::write(root.join("src/a.txt"), format!("{end}\nend\n")).unwrap();
        let pieces: Vec<SentDiff> = (0..MAX_CHANGE_PIECES)
            .map(|n| match n % 2 {
                0 => sent("src/a.txt", Some("end"), "END"),
                _ => sent("src/a.txt", Some("END"), "end"),
            })
            .collect();
        let shown = of_diffs(&root, &["src/a.txt"], &pieces);
        assert!(notes(&shown).contains("describes no change"), "{shown:?}");
        let more = [pieces, vec![sent("src/a.txt", Some("end"), "END")]].concat();
        let shown = of_diffs(&root, &["src/a.txt"], &more);
        assert!(notes(&shown).contains(TOO_LARGE), "{shown:?}");
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(60), "{took:?}");
    }

    #[test]
    fn a_call_that_is_no_edit_has_no_change_whatever_it_sends() {
        let (_dir, root) = tree();
        let diffs = [sent("src/a.txt", Some("one"), "one")];
        let input =
            json!({"path": ".env", "command": "make", "oldString": "one", "newString": "1"});
        for kind in [
            PermissionKind::Execute,
            PermissionKind::Fetch,
            PermissionKind::Read,
            PermissionKind::Search,
        ] {
            for sources in [
                ChangeSources {
                    request_diffs: &diffs,
                    request_input: Some(&input),
                    ..ChangeSources::default()
                },
                ChangeSources {
                    announced_diffs: &diffs,
                    announced_input: Some(&input),
                    ..ChangeSources::default()
                },
            ] {
                let shown = proposed_change(&root, kind, &[".env".into()], sources);
                assert_eq!(shown, None, "{kind:?}");
            }
        }
    }

    #[test]
    fn the_files_a_request_names_are_shown_before_others_it_sends_text_for() {
        let (_dir, root) = tree();
        let others: Vec<SentDiff> = (0..MAX_CHANGE_FILES + 3)
            .map(|n| sent(&format!("src/{n}.txt"), None, "x"))
            .collect();
        let with_text = [others.clone(), vec![sent("src/a.txt", Some("one"), "1")]].concat();
        let shown = of_diffs(&root, &["src/a.txt"], &with_text);
        assert_eq!(drawn(&shown)[0], "= src/a.txt +1 -1");
        let shown = of_diffs(&root, &["src/a.txt"], &others);
        assert_eq!(
            drawn(&shown)[..2],
            ["= src/a.txt".to_string(), format!("! {NO_TEXT_FOR_FILE}")]
        );
        let rows = drawn(&shown);
        assert_eq!(
            rows[rows.len() - 3..],
            [
                "! The request itself does not name this file.".to_string(),
                "= src/22.txt".to_string(),
                "! The request itself does not name this file.".to_string(),
            ]
        );
    }

    #[test]
    fn hostile_hunk_headers_are_refused_and_never_counted_with() {
        let (_dir, root) = tree();
        let max = usize::MAX;
        for hunk in [
            format!("@@ -1 +{max},0 @@\n-one\n"),
            format!("@@ -1 +{max} @@\n-one\n+x\n"),
            format!("@@ -{max},0 +{max},1 @@\n+x\n"),
            format!("@@ -1,{max} +1,{max} @@\n one\n"),
            format!("@@ -1 +{max}0 @@\n-one\n+x\n"),
            "@@ -1,0 +1,0 @@\n".to_string(),
            "@@ -1,0 +0,0 @@\n".to_string(),
            "@@ -0,0 +0,1 @@\n".to_string(),
        ] {
            let shown = of_input(&root, "src/a.txt", copilot(&hunk));
            let rows = drawn(&shown);
            assert!(
                rows[1] == format!("! {UNREADABLE}") || rows[1].contains("is not where the agent"),
                "{hunk}: {rows:?}"
            );
            assert!(
                !rows.iter().any(|row| row == "+1 " || row == "+ "),
                "{hunk}: {rows:?}"
            );
        }
    }

    #[test]
    fn lines_that_look_the_same_are_said_to_differ_in_what_they_differ_in() {
        let (_dir, root) = tree();
        let path = "src/a.txt";
        let of = |text: &str, old: &str, new: &str| {
            std::fs::write(root.join(path), text).unwrap();
            of_input(
                &root,
                path,
                json!({"path": path, "oldString": old, "newString": new}),
            )
        };
        // What differs is behind the cut, which says so itself.
        let start = "a".repeat(MAX_CHANGE_LINE_CHARS);
        let shown = of(&format!("{start}safe\n"), "safe", "evil_payload()");
        assert_eq!(notes(&shown), "", "{shown:?}");
        assert!(lines(&shown)[1].ends_with("on this line, including changes"));
        // The text of a code and the character it stands for.
        let shown = of("let s = \"<U+202E>\";\n", "<U+202E>", "\u{202e}");
        assert!(!notes(&shown).contains("tabs"), "{shown:?}");
        assert!(
            notes(&shown).contains("a hidden character written out here"),
            "{shown:?}"
        );
        let shown = of("\tb\n", "\tb", "    b");
        assert!(
            notes(&shown).contains("they differ in tabs and spaces."),
            "{shown:?}"
        );
        let shown = of("\ta <U+202E>\n", "\ta <U+202E>", "    a \u{202e}");
        assert!(
            notes(&shown).contains("a hidden character written out here"),
            "{shown:?}"
        );
        // Only one of the lines ends otherwise.
        let shown = of("a\nb\n", "a\nb", "a\r\nb");
        assert!(!notes(&shown).contains("tabs"), "{shown:?}");
        assert!(notes(&shown).contains("Windows line breaks"), "{shown:?}");
    }

    #[test]
    fn windows_line_breaks_are_found_and_said_where_they_are() {
        let (_dir, root) = tree();
        // A plain file does not have the text the agent says it replaces.
        let input =
            json!({"path": "src/a.txt", "oldString": "one\r\ntwo", "newString": "one\r\nTWO"});
        let shown = of_input(&root, "src/a.txt", input);
        assert!(
            notes(&shown).contains("was not in the file when the agent asked"),
            "{shown:?}"
        );
        // A patch with Windows line breaks throughout, for a file with plain ones and with its
        // own.
        let patch =
            "--- a/src/a.txt\r\n+++ b/src/a.txt\r\n@@ -1,2 +1,2 @@\r\n one\r\n-two\r\n+TWO\r\n";
        for (text, said) in [
            (FILE.to_string(), true),
            (FILE.replace('\n', "\r\n"), false),
        ] {
            std::fs::write(root.join("src/a.txt"), &text).unwrap();
            let shown = of_input(
                &root,
                "src/a.txt",
                json!({"path": "src/a.txt", "diff": patch}),
            );
            assert_eq!(drawn(&shown)[0], "= src/a.txt +1 -1", "{shown:?}");
            assert!(lines(&shown).contains(&"+2 TWO".to_string()), "{shown:?}");
            assert_eq!(
                notes(&shown).contains("Windows line breaks (CRLF)"),
                said,
                "{shown:?}"
            );
        }
        // An empty line of context without its space, in a patch of a file with Windows ones.
        std::fs::write(root.join("src/a.txt"), "a\r\n\r\nb\r\n").unwrap();
        let input = json!({
            "path": "src/a.txt",
            "diff": "--- a/src/a.txt\n+++ b/src/a.txt\n@@ -1,3 +1,3 @@\n a\r\n\r\n-b\r\n+c\r\n",
        });
        let shown = of_input(&root, "src/a.txt", input);
        assert_eq!(drawn(&shown)[0], "= src/a.txt +1 -1", "{shown:?}");
        assert!(lines(&shown).contains(&"+3 c".to_string()), "{shown:?}");
    }

    #[test]
    fn one_file_named_in_two_ways_is_one_file() {
        let (_dir, root) = tree();
        let absolute = root.join("src/a.txt").display().to_string();
        let shown = of_diffs(
            &root,
            &["src/a.txt"],
            &[
                sent("src/a.txt", Some("one"), "1"),
                sent(&absolute, Some("1\ntwo"), "1\n2"),
            ],
        );
        assert_eq!(drawn(&shown)[0], "= src/a.txt +2 -2");
        assert_eq!(notes(&shown), "");
        assert_eq!(
            drawn(&shown)
                .iter()
                .filter(|row| row.starts_with('='))
                .count(),
            1
        );
    }

    #[test]
    fn a_patch_that_names_another_file_or_renames_says_so() {
        let (_dir, root) = tree();
        let of = |head: &str| {
            let diff = format!("{head}@@ -1 +1 @@\n-one\n+1\n");
            of_input(
                &root,
                "src/a.txt",
                json!({"fileName": "src/a.txt", "diff": diff}),
            )
        };
        let absolute = root.join("src/a.txt").display().to_string();
        for head in [
            "--- a/src/a.txt\n+++ b/src/a.txt\n".to_string(),
            "--- src/a.txt\t2026-01-01\n+++ src/a.txt\t2026-01-02\n".to_string(),
            "--- \"a/src/a.t\\170t\"\n+++ \"b/src/a.txt\"\n".to_string(),
            // As Copilot writes an absolute path.
            format!("--- a{absolute}\n+++ b{absolute}\n"),
        ] {
            assert_eq!(notes(&of(&head)), "", "{head}");
        }
        for head in ["--- a/a.txt\n+++ b/a.txt\n", "--- a/.env\n+++ b/.env\n"] {
            assert!(
                notes(&of(head)).contains("The patch itself names another file: "),
                "{head}"
            );
        }
        for head in [
            "--- a/src/a.txt\n+++ b/src/evil.txt\n",
            "rename from src/a.txt\nrename to src/evil.txt\n--- a/src/a.txt\n+++ b/src/a.txt\n",
        ] {
            let said = notes(&of(head));
            assert!(
                said.contains("The patch also renames the file: src/a.txt → src/evil.txt"),
                "{said}"
            );
        }
        // A Git header without the lines that name the file it is of.
        let shown = of("diff --git a/src/evil.txt b/src/evil.txt\n");
        assert!(notes(&shown).contains(UNREADABLE));
    }

    #[test]
    fn what_is_read_from_disk_for_one_card_is_capped() {
        let (_dir, root) = tree();
        let fit = MAX_CHANGE_DISK_BYTES / MAX_FILE_BYTES;
        let text = format!("{}\nend\n", "x".repeat(MAX_FILE_BYTES - 5));
        let diffs: Vec<SentDiff> = (0..fit + 2)
            .map(|n| {
                std::fs::write(root.join(format!("{n}.txt")), &text).unwrap();
                sent(&format!("{n}.txt"), Some("end"), "END")
            })
            .collect();
        let shown = of_diffs(&root, &[], &diffs);
        let too_much = drawn(&shown)
            .iter()
            .filter(|row| row.contains("too large to compare together"))
            .count();
        assert_eq!(too_much, 2, "{shown:?}");
        // So are the changes looked for, over all files.
        std::fs::write(root.join("a"), "x").unwrap();
        std::fs::write(root.join("b"), "x").unwrap();
        let mut diffs = vec![sent("a", Some("x"), "x"); MAX_CHANGE_PIECES];
        diffs.push(sent("b", Some("x"), "y"));
        assert!(notes(&of_diffs(&root, &[], &diffs)).contains(TOO_LARGE));
    }

    #[test]
    fn one_character_left_out_is_one() {
        let (_dir, root) = tree();
        let text = "a".repeat(MAX_CHANGE_LINE_CHARS + 1);
        let shown = of_diffs(&root, &["n"], &[sent("n", None, &text)]);
        assert!(
            lines(&shown)[0].ends_with("… 1 more character on this line, including changes"),
            "{shown:?}"
        );
    }

    #[test]
    fn a_change_sent_in_two_forms_that_do_not_agree_is_shown_in_both() {
        let (_dir, root) = tree();
        let both = |diff: SentDiff, input: Value| {
            let diffs = [diff];
            change(
                &root,
                &["src/a.txt"],
                ChangeSources {
                    request_diffs: &diffs,
                    request_input: Some(&input),
                    ..ChangeSources::default()
                },
            )
        };
        let whole = |old: &str, new: &str| sent("src/a.txt", Some(FILE), &FILE.replace(old, new));
        let replace = |old: &str, new: &str, all: bool| json!({"path": "src/a.txt", "oldString": old, "newString": new, "replaceAll": all});
        // The same, as the agents send it: said once.
        for (diff, input) in [
            (whole("five", "5"), replace("five", "5", false)),
            (whole("e", "E"), replace("e", "E", true)),
            (sent("src/a.txt", Some("e"), "E"), replace("e", "E", true)),
            (
                whole(FILE, "new\n"),
                json!({"path": "src/a.txt", "content": "new\n"}),
            ),
            (
                sent("src/a.txt", None, "new\n"),
                json!({"path": "src/a.txt", "content": "new\n"}),
            ),
        ] {
            let shown = both(diff, input);
            assert!(!notes(&shown).contains("form"), "{shown:?}");
            assert_eq!(
                drawn(&shown)
                    .iter()
                    .filter(|row| row.starts_with('='))
                    .count(),
                1
            );
        }
        let shown = both(whole("five", "5"), replace("five", "evil", false));
        assert!(notes(&shown).contains(OTHER_FORM), "{shown:?}");
        assert!(lines(&shown).contains(&"+5 5".to_string()), "{shown:?}");
        assert!(lines(&shown).contains(&"+5 evil".to_string()), "{shown:?}");
        // One GlintDiff cannot read, also when what is shown comes from the announcement.
        let diffs = [whole("five", "5")];
        let patch = json!({"patchText": "*** Begin Patch"});
        let sources = ChangeSources {
            request_input: Some(&patch),
            announced_diffs: &diffs,
            ..ChangeSources::default()
        };
        let shown = change(&root, &["src/a.txt"], sources);
        assert!(notes(&shown).contains(OTHER_FORM_UNREADABLE), "{shown:?}");
        let shown = both(whole("five", "5"), json!({"patchText": "*** Begin Patch"}));
        assert!(notes(&shown).contains(OTHER_FORM_UNREADABLE), "{shown:?}");
    }

    /// What opencode 2.4.3 sends for its patch tool: the patch's text, and the text of every
    /// file before and after it, a renamed one under its new name alone.
    #[test]
    fn a_begin_patch_text_that_says_what_the_diffs_say_is_no_second_form() {
        let (_dir, root) = tree();
        let write = |name: &str, text: &str| std::fs::write(root.join(name), text).unwrap();
        write("a.txt", "one\ntwo\nthree\nfour\n");
        write("gone.txt", "bye\n");
        write("mv.txt", "alpha\n  beta\ngamma\n");
        let patch = "*** Begin Patch\n*** Update File: a.txt\n@@ one\n-two\n+TWO\n three\n\
                     *** Add File: new.txt\n+hello\n*** Delete File: gone.txt\n\
                     *** Update File: mv.txt\n*** Move to: moved.txt\n@@\n alpha\n-beta\n+BETA\n\
                     *** End Patch";
        let paths = ["a.txt", "new.txt", "gone.txt", "mv.txt", "moved.txt"];
        let full: Vec<String> = paths
            .iter()
            .map(|path| root.join(path).display().to_string())
            .collect();
        let named: Vec<&str> = full.iter().map(String::as_str).collect();
        let diffs = |moved: &str| {
            [
                sent(
                    named[0],
                    Some("one\ntwo\nthree\nfour\n"),
                    "one\nTWO\nthree\nfour\n",
                ),
                sent(named[1], None, "hello\n"),
                sent(named[2], Some("bye\n"), ""),
                sent(named[4], Some("alpha\n  beta\ngamma\n"), moved),
            ]
        };
        let shown = |moved: &str, patch: &str| {
            let input = json!({ "patchText": patch });
            change(
                &root,
                &named,
                ChangeSources {
                    request_diffs: &diffs(moved),
                    request_input: Some(&input),
                    announced_input: Some(&input),
                    ..ChangeSources::default()
                },
            )
        };
        let agreed = shown("alpha\nBETA\ngamma\n", patch);
        assert_eq!(
            drawn(&agreed),
            [
                "= a.txt +1 -1",
                " 1 one",
                "-2 two",
                "+2 TWO",
                " 3 three",
                " 4 four",
                "= new.txt +1 -0",
                "! A new file.",
                "+1 hello",
                "= gone.txt +0 -1",
                "! The file is deleted.",
                "-1 bye",
                "= moved.txt +1 -1",
                "! The patch also renames the file: mv.txt → moved.txt.",
                " 1 alpha",
                "-2   beta",
                "+2 BETA",
                " 3 gamma",
            ]
        );
        // One word that differs is enough to show both.
        let other = shown("alpha\nBETA!\ngamma\n", patch);
        assert!(notes(&other).contains(OTHER_FORM), "{other:?}");
        assert!(lines(&other).contains(&"+ BETA!".to_string()), "{other:?}");
        assert!(
            lines(&other).iter().any(|line| line == "+ BETA"),
            "{other:?}"
        );
        // So is a file that only one of them has.
        for more in [
            "*** Add File: evil.sh\n+x\n*** End Patch",
            "*** Delete File: src/a.txt\n*** End Patch",
        ] {
            let other = shown(
                "alpha\nBETA\ngamma\n",
                &patch.replace("*** End Patch", more),
            );
            assert!(notes(&other).contains(OTHER_FORM), "{other:?}");
            assert!(
                notes(&other).contains("The request itself does not name this file."),
                "{other:?}"
            );
        }
        // A name that something has already is said.
        write("moved.txt", "in the way\n");
        let over = shown("alpha\nBETA\ngamma\n", patch);
        assert!(notes(&over).contains("takes its place"), "{over:?}");
        assert!(!notes(&over).contains("form"), "{over:?}");
    }

    #[test]
    fn a_begin_patch_text_alone_is_shown_where_its_lines_are() {
        let (_dir, root) = tree();
        let of = |body: &str| {
            let input = json!(format!("*** Begin Patch\n{body}\n*** End Patch"));
            change(
                &root,
                &["src/a.txt"],
                ChangeSources {
                    announced_input: Some(&input),
                    ..ChangeSources::default()
                },
            )
        };
        let shown = of("*** Update File: src/a.txt\n@@\n-five\n+5");
        assert!(lines(&shown).contains(&"-5 five".to_string()), "{shown:?}");
        assert!(!notes(&shown).contains("form"), "{shown:?}");
        // The agent may find what is not written so. GlintDiff does not say where.
        let shown = of("*** Update File: src/a.txt\n@@\n-  five\n+5");
        assert!(notes(&shown).contains("was not in the file when the agent asked"));
        assert_eq!(lines(&shown), ["-   five", "+ 5"]);
        let shown = of("*** Update File: src/a.txt\n+last");
        assert!(notes(&shown).contains("where it goes"), "{shown:?}");
        assert_eq!(lines(&shown), ["+ last"]);
        let shown = of("*** Delete File: src/none.txt");
        assert!(notes(&shown).contains("which is not there"), "{shown:?}");
        let shown = of("*** Update File: ./src/a.txt\n-five\n*** Delete File: src/a.txt");
        assert!(notes(&shown).contains(UNREADABLE), "{shown:?}");
    }

    #[test]
    fn a_patch_made_to_take_long_does_not() {
        let (_dir, root) = tree();
        let text = "\n".repeat(MAX_FILE_BYTES / 4);
        let mut patch = "*** Begin Patch\n".to_string();
        let mut diffs = Vec::new();
        for n in 0..4 {
            std::fs::write(root.join(format!("{n}.txt")), &text).unwrap();
            let lines = "-\n".repeat(50_000);
            patch.push_str(&format!("*** Update File: {n}.txt\n@@\n{lines}-x\n"));
            diffs.push(sent(&format!("{n}.txt"), Some(&text), "x"));
        }
        patch.push_str("*** End Patch");
        let input = json!({ "patchText": patch });
        let started = std::time::Instant::now();
        let shown = change(
            &root,
            &["0.txt"],
            ChangeSources {
                request_diffs: &diffs,
                request_input: Some(&input),
                ..ChangeSources::default()
            },
        );
        assert!(notes(&shown).contains("form"), "{shown:?}");
        // Far above what it takes on a busy machine, and far below what it takes without a limit.
        assert!(started.elapsed().as_secs() < 120, "{:?}", started.elapsed());
    }

    #[test]
    fn hostile_characters_are_shown_and_not_obeyed() {
        let (_dir, root) = tree();
        let text =
            "let a = \"\u{202e}evil\u{2066}\";\u{1b}[2J\u{200b}\u{7}\r x\u{2028}y\u{e0041}\n";
        let path = "src/\u{202e}txt.\u{1b}a\nb.rs";
        let shown = of_diffs(&root, &[path], &[sent(path, None, text)]);
        // Windows allows no such name, so it does not say that the file is new, and no line has
        // a number.
        let number = if cfg!(windows) { "" } else { "1" };
        assert_eq!(
            lines(&shown),
            [format!(
                "+{number} let a = \"<U+202E>evil<U+2066>\";<U+001B>[2J<U+200B><U+0007><U+000D> \
              x<U+2028>y<U+E0041>"
            )]
        );
        assert_eq!(
            drawn(&shown)[0],
            "= src/<U+202E>txt.<U+001B>a<U+000A>b.rs +1 -0"
        );
        for row in drawn(&shown) {
            assert!(
                !row.chars()
                    .any(|ch| ch.is_control() || is_bidi_control(ch) || is_unseen(ch)),
                "{row:?}"
            );
        }
        // A command keeps its lines.
        assert_eq!(visible_text("a\n\u{1b}b\tc"), "a\n<U+001B>b    c");
        assert_eq!(visible_text("naïve 日本語 ❤️"), "naïve 日本語 ❤️");
        // The emphasis is of the text as it is shown.
        let input =
            json!({"path": "src/a.txt", "oldString": "five", "newString": "five \u{202e}x"});
        let shown = of_input(&root, "src/a.txt", input);
        let ChangeRow::Line(added) = shown
            .rows
            .iter()
            .find(|row| matches!(row, ChangeRow::Line(line) if line.kind == DiffLineKind::Added))
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(added.text, "five <U+202E>x");
        let emphasized: String = added
            .emphasis
            .iter()
            .map(|at| &added.text[at.clone()])
            .collect();
        assert_eq!(emphasized, " <U+202E>x");
    }

    #[test]
    fn what_the_lines_cannot_show_is_said() {
        let (_dir, root) = tree();
        // Windows line breaks: the agent's plain text is found all the same.
        std::fs::write(root.join("src/a.txt"), FILE.replace('\n', "\r\n")).unwrap();
        let input = json!({"path": "src/a.txt", "oldString": "four\nfive", "newString": "4\n5"});
        let shown = of_input(&root, "src/a.txt", input);
        assert_eq!(drawn(&shown)[0], "= src/a.txt +2 -2");
        assert_eq!(notes(&shown), "");
        assert!(lines(&shown).contains(&"-4 four".to_string()));
        let shown = of_diffs(&root, &["src/a.txt"], &[sent("src/a.txt", None, FILE)]);
        assert!(notes(&shown).contains("Windows line breaks (CRLF) become plain ones"));
        // The end of the file, and tabs.
        std::fs::write(root.join("src/a.txt"), "a\n\tb\n").unwrap();
        let shown = of_diffs(&root, &["src/a.txt"], &[sent("src/a.txt", None, "a\n\tb")]);
        assert!(notes(&shown).contains("The line break at the end of the file is removed."));
        let input = json!({"path": "src/a.txt", "oldString": "\tb", "newString": "    b"});
        let shown = of_input(&root, "src/a.txt", input);
        assert!(notes(&shown).contains("look the same here"), "{shown:?}");
        // Everything goes.
        let input = json!({"path": "src/a.txt", "oldString": "a\n\tb\n", "newString": ""});
        assert!(notes(&of_input(&root, "src/a.txt", input)).contains("emptied or deleted"));
        // Nothing does.
        let input = json!({"path": "src/a.txt", "oldString": "a", "newString": "a"});
        assert!(notes(&of_input(&root, "src/a.txt", input)).contains("describes no change"));
    }

    #[test]
    fn only_regular_text_files_of_the_worktree_are_read() {
        let (dir, root) = tree();
        std::fs::write(dir.path().join("secret.txt"), "secret one\n").unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".git/config"), "secret one\n").unwrap();
        std::fs::write(root.join("bin.dat"), b"\xff\xfeone").unwrap();
        let outside = dir.path().join("secret.txt").display().to_string();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut paths = vec![
            (outside.as_str(), "not in the worktree"),
            ("../secret.txt", "not in the worktree"),
            (".git/config", "not in the worktree"),
            ("src", "not a regular file"),
            ("bin.dat", "not UTF-8 text"),
        ];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("secret.txt"), root.join("link")).unwrap();
            paths.push(("link", "not in the worktree"));
        }
        for (path, why) in paths {
            for old in [Some("one"), None] {
                let shown = of_diffs(&root, &[path], &[sent(path, old, "two")]);
                assert!(notes(&shown).contains(why), "{path}: {shown:?}");
                assert!(
                    !format!("{shown:?}").contains("secret one"),
                    "{path}: {shown:?}"
                );
                assert!(
                    lines(&shown).contains(&"+ two".to_string()),
                    "{path}: {shown:?}"
                );
            }
        }
    }

    #[test]
    fn the_text_of_an_input_is_compared_by_what_it_is() {
        let of = |value: Value| EditText::of(Some(&value));
        let asked = of(json!({"filePath": "a", "oldString": "x", "newString": "y"}));
        assert!(asked.covers(&of(json!({"path": "a", "old_str": "x", "new_str": "y"}))));
        assert!(asked.covers(&of(json!({"old_str": "x", "replace_all": false}))));
        assert!(asked.covers(&of(json!({}))));
        assert!(asked.covers(&EditText::of(None)));
        for other in [
            json!({"oldString": "x", "newString": "z"}),
            json!({"oldString": "y", "newString": "y"}),
            json!({"content": "y"}),
            json!({"oldString": "x", "newString": "y", "replaceAll": true}),
            json!("*** Begin Patch"),
        ] {
            assert!(!asked.covers(&of(other.clone())), "{other}");
        }
    }
}
