//! What a Code Mode permission card says of a request besides its title, what it acts on and its
//! change: every value the agent sent that nothing else on the card shows, the folder a command
//! runs in, and what the agent takes the answer for.
//!
//! Nothing is judged here and nothing is dropped in silence. What the agent sent is made safe to
//! draw ([`visible_text`]), what is too long to show whole says so, and the same values are what
//! an approval of the card holds for ([`super::code_mode::Approval`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::code_mode::PermissionKind;
use super::permission_change::{EditText, one_line, visible_text};

/// Every key an agent's input names a file under. All that reads a path from an input goes by
/// this list, so a path that is approved is one that is shown.
pub(super) const PATH_KEYS: &[&str] = &[
    "filePath",
    "file_path",
    "filepath",
    "path",
    "fileName",
    "notebook_path",
];
const COMMAND_KEYS: &[&str] = &["command", "cmd"];
const ADDRESS_KEYS: &[&str] = &["url", "uri"];
/// Keys of a command's input that name the folder it runs in.
const FOLDER_KEYS: &[&str] = &["workdir", "cwd", "workingDirectory", "working_directory"];

/// What the card of a command says above it when it does not run in the worktree: short, so it
/// takes one row, and no command hides it. Where that is comes below the command.
pub(super) const OUTSIDE_WORKTREE: &str = "Runs outside the worktree";

/// What an input that is no object, and so has no keys, is listed under.
const WHOLE_INPUT: &str = "input";

/// The most values of a request a card lists.
pub const MAX_LISTED_VALUES: usize = 200;
/// The most characters of one of them.
pub const MAX_LISTED_VALUE_CHARS: usize = 2_000;
/// The most characters of all of them.
pub const MAX_LISTED_CHARS: usize = 60_000;
/// A value longer than this comes after the short ones, so no long text pushes a name away.
const SHORT_VALUE_CHARS: usize = 200;

/// A line, or several, of what a card says a request is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Detail {
    /// The agent's own words, safe to draw.
    Sent(String),
    /// A sentence of GlintDiff's.
    Note(String),
}

impl Detail {
    pub fn text(&self) -> &str {
        match self {
            Self::Sent(text) | Self::Note(text) => text,
        }
    }
}

/// The paths `input` names.
pub(super) fn named_paths(input: Option<&Value>) -> Vec<PathBuf> {
    PATH_KEYS
        .iter()
        .filter_map(|key| input?.get(*key)?.as_str())
        .map(PathBuf::from)
        .collect()
}

/// The command `input` runs, with the key it is under.
fn command(input: &Value) -> Option<(&'static str, String)> {
    first(input, COMMAND_KEYS)
}

/// The address `input` fetches, with the key it is under.
fn address(input: &Value) -> Option<(&'static str, String)> {
    first(input, ADDRESS_KEYS)
}

fn first(input: &Value, keys: &[&'static str]) -> Option<(&'static str, String)> {
    keys.iter().find_map(|key| {
        let text = match input.get(*key)? {
            Value::String(text) => text.clone(),
            Value::Array(words) => words
                .iter()
                .map(|word| word.as_str().map(shell_word))
                .collect::<Option<Vec<_>>>()?
                .join(" "),
            _ => return None,
        };
        Some((*key, text))
    })
}

/// `word` as a shell would have to be given it to take it for one word.
fn shell_word(word: &str) -> String {
    let plain = |ch: char| ch.is_alphanumeric() || "-_./:=,@%+".contains(ch);
    if !word.is_empty() && word.chars().all(plain) {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// What `input` runs, for a command, or fetches.
pub(super) fn acts_on(kind: PermissionKind, input: Option<&Value>) -> Option<String> {
    let input = input?;
    match kind {
        PermissionKind::Execute => command(input),
        PermissionKind::Fetch => address(input),
        _ => None,
    }
    .map(|(_, text)| text)
}

/// The folders `input` says its command runs in, as written.
fn folders(input: Option<&Value>) -> Vec<&str> {
    FOLDER_KEYS
        .iter()
        .filter_map(|key| input?.get(*key)?.as_str())
        .filter(|folder| !folder.is_empty())
        .collect()
}

/// `folder` as a sentence names it, in quotes where it would not be seen.
fn folder_name(folder: &str) -> String {
    if folder.trim().is_empty() {
        format!("\"{}\"", one_line(folder))
    } else {
        one_line(folder)
    }
}

/// `folder` as one path for the same folder, however it is named: links followed, from the
/// working tree `root` when it is relative. As it is written when it is not there.
fn resolved_folder(root: &Path, folder: &str) -> Result<PathBuf, PathBuf> {
    let full = root.join(folder);
    full.canonicalize().map_err(|_| full)
}

fn canonical(workdir: &Path) -> PathBuf {
    workdir
        .canonicalize()
        .unwrap_or_else(|_| workdir.to_path_buf())
}

/// What an approval of a request holds for besides its kind, files, text, command or address.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestValues {
    /// Where a command may run; empty for a call that is no command.
    folders: BTreeSet<PathBuf>,
    /// The values its card listed, by the key of the input they are under.
    listed: BTreeMap<String, Vec<Value>>,
    /// The card listed all of the input, or said that there is none, so a key it did not have is
    /// new to the reviewer.
    all: bool,
}

impl RequestValues {
    pub fn merge(&mut self, other: Self) {
        self.folders.extend(other.folders);
        self.all |= other.all;
        for (key, values) in other.listed {
            self.listed.entry(key).or_default().extend(values);
        }
    }

    /// Whether `input`, which the agent reports for the approved call, says something else than
    /// the card did: that the command runs in another folder, or another value for a key the
    /// card listed.
    pub fn are_exceeded_by(&self, workdir: &Path, input: Option<&Value>) -> bool {
        let root = canonical(workdir);
        let elsewhere = !self.folders.is_empty()
            && folders(input).into_iter().any(|folder| {
                let folder = resolved_folder(&root, folder).unwrap_or_else(|folder| folder);
                !self.folders.contains(&folder)
            });
        let differs = |key: &str, value: &Value| match self.listed.get(key) {
            Some(known) => !known.contains(value),
            None => self.all && !value.is_null(),
        };
        elsewhere
            || match input {
                None => false,
                Some(Value::Object(input)) => input.iter().any(|(key, value)| differs(key, value)),
                Some(input) => differs(WHOLE_INPUT, input),
            }
    }
}

/// A request as this module reads it.
pub(super) struct Request<'a> {
    /// `Other` also for a call another MCP server's tool is named for, whatever its kind.
    pub kind: PermissionKind,
    /// The names of its tool.
    pub names: &'a [String],
    pub title: &'a str,
    pub input: Option<&'a Value>,
    /// What the call was announced with, for what the request leaves out.
    pub announced: Option<&'a Value>,
    pub locations: &'a [PathBuf],
    /// The files the rest of the card names.
    pub paths: &'a [PathBuf],
    /// The text the request was sent with, block by block.
    pub texts: &'a [String],
    /// It was sent with something that is not on the card: no text, or a diff the card does not
    /// show as a change.
    pub other_content: bool,
    /// What the agent calls the answer that allows it once.
    pub allow_name: &'a str,
}

/// Whether `name` is that of a tool of an MCP server, as agents write it.
pub(super) fn is_mcp_name(name: &str) -> bool {
    name.starts_with("mcp__")
}

/// What the card of `request` says besides its title, its targets and its change, and what of
/// that an approval holds for.
pub(super) fn listed(workdir: &Path, request: &Request<'_>) -> (Vec<Detail>, RequestValues) {
    let mut card = Listing::default();
    let kind = request.kind;
    let mut values = RequestValues::default();
    if kind == PermissionKind::Other {
        for name in request.names {
            if !request.title.contains(name.as_str()) {
                card.note(format!("The tool's name is {}.", one_line(name)));
            }
        }
    }
    let mut in_folder = request.locations.to_vec();
    let root = canonical(workdir);
    if kind == PermissionKind::Execute {
        let mut notes: Vec<Option<String>> = Vec::new();
        let mut found: Vec<PathBuf> = Vec::new();
        let mut outside = false;
        let named = [folders(request.input), folders(request.announced)].concat();
        for folder in named {
            let resolved = resolved_folder(&root, folder);
            let note = folder_note(&root, folder, &resolved);
            outside |= resolved.as_ref().is_ok_and(|full| !full.starts_with(&root));
            // Also as it is written, for a command that removes the folder it ran in.
            values.folders.insert(root.join(folder));
            let folder = resolved.unwrap_or_else(|folder| folder);
            in_folder.retain(|path| resolve_location(&root, path) != folder);
            values.folders.insert(folder.clone());
            if !found.contains(&folder) {
                found.push(folder);
                notes.push(note);
            }
        }
        if outside {
            card.note(OUTSIDE_WORKTREE.to_string());
        }
        // Nothing is said of the worktree itself, unless another folder is named too.
        let several = found.len() > 1;
        for note in notes {
            match note {
                Some(note) => card.note(note),
                None if several => card.note("Runs in the worktree itself.".to_string()),
                None => {}
            }
        }
        if several {
            card.note("The agent names more than one folder for this command.".to_string());
        }
        if values.folders.is_empty() {
            values.folders.insert(root.clone());
        }
        in_folder.retain(|path| resolve_location(&root, path) != root);
    }
    // Where a call that is about no file says it has to do with one.
    if matches!(kind, PermissionKind::Execute | PermissionKind::Fetch) {
        let shown: BTreeSet<String> = in_folder
            .iter()
            .map(|path| {
                one_line(
                    &path
                        .strip_prefix(workdir)
                        .unwrap_or(path)
                        .display()
                        .to_string(),
                )
            })
            .collect();
        for path in shown.iter().take(MAX_LISTED_VALUES) {
            card.note(format!("The agent also names {path}."));
        }
        card.more(shown.len().saturating_sub(MAX_LISTED_VALUES));
    }

    let empty = serde_json::Map::new();
    let object = |input: Option<&'_ Value>| match input {
        Some(Value::Object(map)) => map.clone(),
        _ => empty.clone(),
    };
    let input = object(request.input);
    let mut all: Vec<(String, Value)> = match request.input {
        // The text of a patch, which is the change.
        None | Some(Value::Null | Value::Object(_)) => Vec::new(),
        Some(Value::String(_)) if is_edit(kind) => Vec::new(),
        Some(other) => vec![(WHOLE_INPUT.to_string(), other.clone())],
    };
    let named: BTreeSet<PathBuf> = request
        .paths
        .iter()
        .map(|path| resolve_location(&root, path))
        .collect();
    let elsewhere = shown_elsewhere(kind, request.input, |path| {
        named.contains(&resolve_location(&root, Path::new(path)))
    });
    all.extend(input.clone());
    all.extend(
        object(request.announced)
            .into_iter()
            .filter(|(key, _)| !input.contains_key(key)),
    );
    all.retain(|(key, value)| !value.is_null() && !elsewhere(key, value));
    values.all = kind == PermissionKind::Other;
    if values.all && all.is_empty() {
        card.note(match request.input {
            None | Some(Value::Null) => "The agent sent no input for this tool.".to_string(),
            Some(_) => "The input of this tool is empty.".to_string(),
        });
    }
    let mut leaves = Leaves::default();
    for (key, value) in &all {
        leaves.add(key.clone(), value);
    }
    for (key, value) in all {
        // Whether every place is replaced is bound with the text of the change.
        if !(is_edit(kind) && EditText::is_key(&key)) {
            values.listed.entry(key).or_default().push(value);
        }
    }
    let mut more = card.values(leaves);
    for text in request.texts {
        if text.trim().is_empty() {
            continue;
        }
        if card.is_full() {
            more += 1;
        } else if !card.has(text) && !request.title.contains(text) {
            card.value("The agent adds", text);
        }
    }
    card.more(more);
    if request.other_content {
        card.note("The agent sent something else with this request. It is not shown.".to_string());
    }
    if !is_plain_allow(request.allow_name) {
        card.note(format!(
            "To the agent, allowing this once means: {}.",
            one_line(request.allow_name)
        ));
    }
    (card.details, values)
}

fn is_edit(kind: PermissionKind) -> bool {
    matches!(
        kind,
        PermissionKind::Edit | PermissionKind::Delete | PermissionKind::Move
    )
}

/// Which keys of the input another part of the card shows, where `names` says whether it names a
/// file.
fn shown_elsewhere(
    kind: PermissionKind,
    input: Option<&Value>,
    names: impl Fn(&str) -> bool,
) -> impl Fn(&str, &Value) -> bool {
    let acted_on = match kind {
        PermissionKind::Execute => input.and_then(command),
        PermissionKind::Fetch => input.and_then(address),
        _ => None,
    }
    .map(|(key, _)| key);
    let is_named = move |key: &str, value: &Value| {
        PATH_KEYS.contains(&key) && value.as_str().is_some_and(&names)
    };
    move |key, value| match kind {
        PermissionKind::Execute if FOLDER_KEYS.contains(&key) => value.is_string(),
        PermissionKind::Execute | PermissionKind::Fetch => acted_on == Some(key),
        PermissionKind::Read | PermissionKind::Search => is_named(key, value),
        PermissionKind::Edit | PermissionKind::Delete | PermissionKind::Move => {
            is_named(key, value) || EditText::is_key(key) && !EditText::is_replace_all(key, value)
        }
        PermissionKind::Other => false,
    }
}

fn resolve_location(root: &Path, path: &Path) -> PathBuf {
    let full = root.join(path);
    full.canonicalize().unwrap_or(full)
}

/// Where a command runs, when that is not the working tree itself.
fn folder_note(root: &Path, folder: &str, resolved: &Result<PathBuf, PathBuf>) -> Option<String> {
    let name = folder_name(folder);
    let full = match resolved {
        Err(_) => {
            return Some(format!(
                "Runs in {name}, a folder that GlintDiff cannot find."
            ));
        }
        Ok(full) => full,
    };
    Some(match full.strip_prefix(root) {
        Ok(inside) if inside.as_os_str().is_empty() => return None,
        Ok(inside) => format!(
            "Runs in the folder {}.",
            folder_name(&inside.display().to_string())
        ),
        Err(_) => format!(
            "Runs outside the worktree, in {}.",
            one_line(&full.display().to_string())
        ),
    })
}

/// Whether what the agent calls "allow once" is no more than that.
fn is_plain_allow(name: &str) -> bool {
    let words = name.to_lowercase();
    [
        "",
        "once",
        "allow",
        "allow once",
        "approve",
        "approve once",
        "yes",
        "yes, proceed",
        "yes, just this once",
    ]
    .contains(&words.trim())
}

/// The single values of an input, each with the way to it (`files[0].path`).
#[derive(Default)]
struct Leaves {
    kept: Vec<(String, String)>,
    more: usize,
}

impl Leaves {
    /// More are only counted: the short ones are picked from these.
    const MAX: usize = 10_000;

    fn add(&mut self, mut key: String, value: &Value) {
        // No more of it than is shown, and that there is more: it is kept for every value in it.
        if let Some((end, _)) = key.char_indices().nth(SHORT_VALUE_CHARS + 1) {
            key.truncate(end);
        }
        let text = match value {
            Value::Object(map) if !map.is_empty() => {
                for (name, value) in map {
                    self.add(format!("{key}.{name}"), value);
                }
                return;
            }
            Value::Array(items) if !items.is_empty() => {
                for (index, value) in items.iter().enumerate() {
                    self.add(format!("{key}[{index}]"), value);
                }
                return;
            }
            Value::Null => return,
            Value::String(text) if text.is_empty() => "\"\"".to_string(),
            Value::String(text) => text.clone(),
            other => other.to_string(),
        };
        if self.kept.len() < Self::MAX {
            self.kept.push((key, text));
        } else {
            self.more += 1;
        }
    }
}

#[derive(Default)]
struct Listing {
    details: Vec<Detail>,
    /// How many values it lists, and how many characters of them.
    values: usize,
    chars: usize,
}

impl Listing {
    fn note(&mut self, text: String) {
        self.details.push(Detail::Note(text));
    }

    fn more(&mut self, count: usize) {
        match count {
            0 => {}
            1 => self.note("1 more value of this request is not shown.".to_string()),
            n => self.note(format!("{n} more values of this request are not shown.")),
        }
    }

    fn has(&self, text: &str) -> bool {
        let text = visible_text(text.trim());
        self.details
            .iter()
            .any(|detail| detail.text().contains(&text))
    }

    fn is_full(&self) -> bool {
        self.values == MAX_LISTED_VALUES || self.chars >= MAX_LISTED_CHARS
    }

    /// Lists `leaves`, and returns how many there was no room for.
    fn values(&mut self, leaves: Leaves) -> usize {
        let Leaves { mut kept, mut more } = leaves;
        kept.sort_by_key(|(_, text)| {
            text.contains('\n') || text.chars().nth(SHORT_VALUE_CHARS).is_some()
        });
        for (at, (key, text)) in kept.iter().enumerate() {
            if self.is_full() {
                more += kept.len() - at;
                break;
            }
            self.value(key, text);
        }
        more
    }

    /// `key: text`. What follows a line break in the text is set in, so it is not taken for
    /// another key.
    fn value(&mut self, key: &str, text: &str) {
        let end = |text: &str, max: usize| {
            text.char_indices()
                .nth(max)
                .map_or(text.len(), |(at, _)| at)
        };
        let (key, name_rest) = key.split_at(end(key, SHORT_VALUE_CHARS));
        let key = match name_rest {
            "" => one_line(key),
            _ => format!("{}…", one_line(key)),
        };
        let (shown, rest) = text.split_at(end(text, MAX_LISTED_VALUE_CHARS));
        self.values += 1;
        self.chars += shown.chars().count();
        let shown = visible_text(shown);
        self.details.push(Detail::Sent(if shown.contains('\n') {
            format!("{key}:\n    {}", shown.replace('\n', "\n    "))
        } else {
            format!("{key}: {shown}")
        }));
        match rest.chars().count() {
            0 => {}
            1 => self.note(format!("1 more character of {key} is not shown.")),
            n => self.note(format!("{n} more characters of {key} are not shown.")),
        }
    }
}

/// The requests besides edits that the scenes of both apps show.
#[doc(hidden)]
pub mod sample {
    use serde_json::json;

    use super::*;
    use crate::assistant::code_mode::PermissionPrompt;
    use crate::assistant::permission_change::sample::long_command;

    fn prompt(
        id: u64,
        kind: PermissionKind,
        title: &str,
        name: &str,
        input: Value,
    ) -> PermissionPrompt {
        let request = Request {
            kind,
            names: &[name.to_string()],
            title,
            input: Some(&input),
            announced: None,
            locations: &[],
            paths: &[],
            texts: &[],
            other_content: false,
            allow_name: "",
        };
        PermissionPrompt {
            id,
            tool_call_id: format!("call-{id}"),
            kind,
            title: title.to_string(),
            targets: acts_on(kind, Some(&input)).into_iter().collect(),
            files: Vec::new(),
            session_eligible: false,
            more: listed(Path::new("/"), &request).0,
            change: None,
        }
    }

    /// A command that is longer than its card, and runs outside the worktree.
    pub fn command(id: u64) -> PermissionPrompt {
        let input = json!({"command": long_command(), "timeout": 600_000});
        let mut prompt = prompt(id, PermissionKind::Execute, "Run the tests", "shell", input);
        let elsewhere = PathBuf::from("/work/demo-tools");
        let note = folder_note(Path::new("/work/demo"), "../demo-tools", &Ok(elsewhere));
        let above = Some(OUTSIDE_WORKTREE.to_string());
        let notes = above.into_iter().chain(note);
        prompt.more.splice(0..0, notes.map(Detail::Note));
        prompt
    }

    /// A tool of an MCP server that writes somewhere else than in the worktree.
    pub fn tool(id: u64) -> PermissionPrompt {
        let input = json!({
            "owner": "example",
            "repo": "demo",
            "branch": "main",
            "path": "src/limits.rs",
            "message": "Raise the limit",
            "content": "pub const LIMIT: usize = 64;\npub const STEP: usize = 8;\n",
        });
        let name = "mcp__github__create_or_update_file";
        prompt(id, PermissionKind::Other, name, name, input)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn of(input: &Value) -> Vec<Detail> {
        let request = Request {
            kind: PermissionKind::Other,
            names: &[],
            title: "tool",
            input: Some(input),
            announced: None,
            locations: &[],
            paths: &[],
            texts: &[],
            other_content: false,
            allow_name: "Allow once",
        };
        listed(Path::new("/work/demo"), &request).0
    }

    #[test]
    fn a_long_input_is_cut_and_says_so() {
        let many: Vec<usize> = (0..MAX_LISTED_VALUES + 5).collect();
        let shown = of(&json!({"where": "END", "a": "x".repeat(9_000), "many": many}));
        let texts: Vec<&str> = shown.iter().map(Detail::text).collect();
        assert_eq!(texts[..2], ["where: END", "many[0]: 0"]);
        assert_eq!(
            *texts.last().unwrap(),
            "7 more values of this request are not shown."
        );
        let wide: Vec<String> = (0..MAX_LISTED_VALUES)
            .map(|_| "y".repeat(MAX_LISTED_VALUE_CHARS + 1))
            .collect();
        let shown = of(&json!({"where": "END", "wide": wide}));
        assert_eq!(shown[0], Detail::Sent("where: END".into()));
        assert_eq!(
            shown[2],
            Detail::Note("1 more character of wide[0] is not shown.".into())
        );
        let chars: usize = shown.iter().map(|line| line.text().len()).sum();
        assert!(chars < MAX_LISTED_CHARS + 10_000, "{chars}");
        assert!(matches!(shown.last(), Some(Detail::Note(more)) if more.contains("more values")));
    }

    #[test]
    fn a_long_name_is_not_kept_once_for_every_value_under_it() {
        let mut leaves = Leaves::default();
        let name = "k".repeat(20_000);
        leaves.add(name.clone(), &json!(vec![0; 500]));
        leaves.add("outer".into(), &json!({ name: vec![0; 500] }));
        assert_eq!(leaves.kept.len(), 1_000);
        let chars: usize = leaves.kept.iter().map(|(key, _)| key.len()).sum();
        assert!(chars < 1_000 * (SHORT_VALUE_CHARS + 10), "{chars}");
    }

    #[test]
    fn the_texts_of_a_request_count_with_its_values() {
        let input = json!({"many": vec![1; 150]});
        let texts: Vec<String> = (0..20_000).map(|n| format!("text {n}.")).collect();
        let request = Request {
            kind: PermissionKind::Other,
            names: &[],
            title: "tool",
            input: Some(&input),
            announced: None,
            locations: &[],
            paths: &[],
            texts: &texts,
            other_content: false,
            allow_name: "",
        };
        let (shown, _) = listed(Path::new("/work/demo"), &request);
        assert_eq!(shown.len(), MAX_LISTED_VALUES + 1);
        assert_eq!(
            shown[MAX_LISTED_VALUES],
            Detail::Note("19950 more values of this request are not shown.".into())
        );
    }

    #[test]
    fn keys_and_values_are_written_out_and_lines_are_set_in() {
        let shown = of(&json!({"a\nb": "one\u{202e}\ntwo", "c": [], "d": "", "e": {"f": 1.5}}));
        let texts: Vec<&str> = shown.iter().map(Detail::text).collect();
        assert_eq!(
            texts,
            [
                "c: []",
                "d: \"\"",
                "e.f: 1.5",
                "a<U+000A>b:\n    one<U+202E>\n    two",
            ]
        );
    }

    #[test]
    fn a_path_that_only_the_announcement_names_is_listed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "x").unwrap();
        let absolute = dir.path().join("a.txt");
        let input = json!({"fileName": absolute, "diff": "x"});
        for (named, expected) in [("a.txt", None), ("b.txt", Some("path: b.txt"))] {
            let announced = json!({"path": named, "old_str": "x", "new_str": "y"});
            let request = Request {
                kind: PermissionKind::Edit,
                names: &[],
                title: "Edit file",
                input: Some(&input),
                announced: Some(&announced),
                locations: &[],
                paths: std::slice::from_ref(&absolute),
                texts: &[],
                other_content: false,
                allow_name: "",
            };
            let (shown, _) = listed(dir.path(), &request);
            let texts: Vec<&str> = shown.iter().map(Detail::text).collect();
            assert_eq!(texts, expected.into_iter().collect::<Vec<_>>());
        }
    }

    #[test]
    fn folders_that_do_not_agree_are_all_named() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let input = json!({"command": "make", "workdir": "sub"});
        for (cwd, expected) in [
            ("sub", vec!["Runs in the folder sub."]),
            (
                ".",
                vec!["Runs in the folder sub.", "Runs in the worktree itself."],
            ),
            (
                "gone",
                vec![
                    "Runs in the folder sub.",
                    "Runs in gone, a folder that GlintDiff cannot find.",
                    "The agent names more than one folder for this command.",
                ],
            ),
        ] {
            let announced = json!({"command": "make", "cwd": cwd});
            let request = Request {
                kind: PermissionKind::Execute,
                names: &[],
                title: "make",
                input: Some(&input),
                announced: Some(&announced),
                locations: &[],
                paths: &[],
                texts: &[],
                other_content: false,
                allow_name: "",
            };
            let (shown, _) = listed(dir.path(), &request);
            let texts: Vec<&str> = shown.iter().map(Detail::text).collect();
            for said in expected {
                assert!(texts.contains(&said), "{cwd}: {said}: {texts:?}");
            }
            assert_eq!(texts.len() > 1, cwd != "sub", "{texts:?}");
        }
    }

    #[test]
    fn the_words_of_a_command_are_told_apart() {
        let input = json!({"command": ["sh", "-c", "it's here", ""]});
        assert_eq!(
            acts_on(PermissionKind::Execute, Some(&input)).unwrap(),
            r"sh -c 'it'\''s here' ''"
        );
        // One that is no list of words is listed value by value.
        let input = json!({"command": ["sh", {"x": 1}]});
        assert_eq!(acts_on(PermissionKind::Execute, Some(&input)), None);
    }
}
