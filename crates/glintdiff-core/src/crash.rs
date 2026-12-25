//! The crash guard: a panic in either app is written down, on this computer only, and offered
//! to the user on the next start.
//!
//! **Recording** ([`install`]). The terminal UI and the desktop window install one panic hook
//! early in `main`; a subcommand and an MCP server do not. When a thread panics, the hook
//!
//! 1. gives the terminal back first, when the app had taken it over (the `restore` function
//!    the TUI hands in), so what follows is readable and the shell is usable;
//! 2. runs the hook that was installed before it, which is Rust's default one: the message on
//!    stderr is what it always was;
//! 3. writes a report into the crash directory ([`crate::config_paths::ConfigPaths::crash_dir`],
//!    `crashes/` in the per-user state directory) and names the file on stderr.
//!
//! A report holds the app and its version, the commit it was built from when the build knows
//! it, the operating system and architecture, the thread, the panic's location and message,
//! and a backtrace taken whether `RUST_BACKTRACE` is set or not. Nothing else: no file
//! contents, no diff, no comment, no commit message, no setting and no token is ever put into
//! one. The parts that come from the running program (the message, the location, the thread
//! name, the backtrace) go through a [`Redactor`] first, which replaces the home directory,
//! the paths of the repositories opened in this process, the working directory, the user's
//! name and the values of the environment variables. The message is whatever the code that
//! panicked wrote into it: a value it formatted there is redacted where it is one of those,
//! and is otherwise kept as written. That is the one part of a report whose content cannot be
//! guaranteed, which is why a report is only ever shown and never sent.
//!
//! **Limits.** A report is at most [`MAX_REPORT_BYTES`]; a run writes at most two, and the
//! directory keeps the newest [`MAX_REPORTS`], the hook deleting older ones when it writes. A
//! panic that something catches reaches the hook too, so a run that quits normally deletes the
//! reports it wrote ([`discard_reports_of_this_run`]), but for one of a panic whose effect the
//! user was shown ([`keep_report_of_caught_panic`]). A report is written to a temporary file
//! readable by its owner only, which is then renamed into place, so a reader never sees half
//! of one. The directory itself is made readable by its owner only.
//!
//! **Safety of the hook.** It runs while the program is failing, so it is written not to fail
//! itself: no `unwrap`, no indexing, string cuts on character boundaries, every I/O error
//! ignored, stderr written without `eprintln!` (which panics when stderr is closed). It never
//! waits for a lock: the repositories noted so far are taken with `try_lock`, and without them
//! the report is still redacted by everything else. Without a crash directory (no home
//! directory, no state directory) the hook only does steps 1 and 2.
//!
//! **Reading** ([`unread_reports`], [`CrashCheck`]). On the next start an app looks for the
//! reports it wrote that nobody has looked at yet. Only files whose names this module gives
//! are read, at most [`MAX_REPORT_BYTES`] each, and never more than a fixed number of
//! directory entries is looked at. Once the user has acted on a report (viewed, copied,
//! reported or dismissed it) it is marked read ([`mark_read`]: renamed, not deleted, so it stays where
//! the user can find it until newer ones push it out). [`CrashNotice`] is that notice as both
//! frontends draw it. Two apps starting at once may both
//! offer the same report; the first to mark it read wins and the other's rename finds nothing
//! to do, which is not an error.
//!
//! **Reporting** ([`issue_url`]) builds the address of a new GitHub issue with the report in
//! its body, cut to a length a browser and GitHub accept. It is opened only when the user asks
//! for it; opening it hands the report to github.com in the address, and the issue is posted
//! only when the user submits it.
//!
//! Signals (`SIGSEGV`, `SIGABRT`), Windows SEH exceptions and GPU driver faults never reach a
//! panic hook and are not recorded.

use std::backtrace::Backtrace;
use std::cell::RefCell;
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};

use crate::worker::WorkerNotify;

/// The most reports the directory keeps. Writing one more deletes the oldest.
pub const MAX_REPORTS: usize = 10;

/// The largest report written, and the largest file read as one.
pub const MAX_REPORT_BYTES: usize = 64 * 1024;

/// The most of a panic message a report keeps.
const MAX_MESSAGE_BYTES: usize = 4 * 1024;

/// The most directory entries looked at when the directory is listed: it is GlintDiff's own,
/// and anything with more entries than this was not filled by it.
const MAX_DIR_ENTRIES: usize = 512;

/// The most repositories remembered for redaction. The newest are kept.
const MAX_NOTED_REPOSITORIES: usize = 48;

/// A temporary file older than this was left by a write that did not finish.
const STALE_TEMP_AGE: Duration = Duration::from_secs(60 * 60);

/// The longest issue address [`issue_url`] builds. GitHub refuses much longer ones, and some
/// browsers cut them.
pub const MAX_ISSUE_URL_CHARS: usize = 8000;

const REPORT_PREFIX: &str = "crash-";
const READ_SUFFIX: &str = ".read.txt";
const UNREAD_SUFFIX: &str = ".txt";
const TEMP_PREFIX: &str = ".crash-tmp-";

static FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// The most reports one run writes. A panic that something catches (a highlighter that guards
/// itself, a task of an async runtime) reaches the hook too, and one that repeats must not push
/// the reports of other runs out.
const MAX_REPORTS_PER_RUN: u64 = 2;

/// How many reports this run has written.
static REPORTS_THIS_RUN: AtomicU64 = AtomicU64::new(0);

/// The reports this run wrote, for [`discard_reports_of_this_run`].
fn written_this_run() -> &'static Mutex<Vec<PathBuf>> {
    static WRITTEN: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    WRITTEN.get_or_init(|| Mutex::new(Vec::new()))
}

thread_local! {
    /// The report of the last panic of this thread, for [`keep_report_of_caught_panic`]. `None`
    /// when that panic left none.
    static LAST_REPORT: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// Notes the report of a panic of this thread. For the hook: it never panics.
fn note_last_report(path: Option<PathBuf>) {
    let _ = LAST_REPORT.try_with(|last| {
        if let Ok(mut last) = last.try_borrow_mut() {
            *last = path;
        }
    });
}

/// Deletes the reports this run wrote: the app is ending normally, so a panic it had was caught
/// and is no crash to offer on the next start. Called where an app quits (the TUI when its
/// event loop returns, the desktop app in its quit hook). A report that
/// [`keep_report_of_caught_panic`] kept stays.
pub fn discard_reports_of_this_run() {
    let paths = match written_this_run().lock() {
        Ok(mut written) => std::mem::take(&mut *written),
        Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
    };
    for path in paths {
        let _ = std::fs::remove_file(path);
    }
}

/// Keeps the report of the panic this thread has just caught although the app may quit normally:
/// the user was shown that something failed, so the report is one to offer on the next start.
/// Every other report of this run is still deleted then. Returns whether that panic left a
/// report, which it does not once the run has written as many as it may. Asked once per panic,
/// on the thread that caught it, before anything else there can panic.
pub fn keep_report_of_caught_panic() -> bool {
    let Some(path) = LAST_REPORT.take() else {
        return false;
    };
    match written_this_run().lock() {
        Ok(mut written) => written.retain(|p| *p != path),
        Err(poisoned) => poisoned.into_inner().retain(|p| *p != path),
    }
    true
}

// ----- Redaction ------------------------------------------------------------------------------

/// Replaces what identifies the user or their repositories in text that goes into a report.
///
/// - **Literals** are replaced wherever they occur, the longest first, so a repository inside
///   the home directory is named as a repository: the home directory (`~`), each repository
///   path (`<repo>`), the working directory (`<cwd>`) and the value of every environment
///   variable of at least [`MIN_ENV_VALUE_CHARS`] characters (`<env:NAME>`). A path is also
///   matched with its backslashes doubled, as `{:?}` writes a Windows path.
/// - **Words** are replaced only where they stand alone, between characters that are not
///   letters or digits: the user's name (`<user>`), so that `alex` goes and `alexandria`
///   stays.
///
/// A path with fewer than two parts below the root (`/`, `/tmp`, `C:\`) is not redacted:
/// it names nothing of the user's and would take every path in the report with it.
#[derive(Clone, Debug, Default)]
pub struct Redactor {
    literals: Vec<(String, String)>,
    words: Vec<String>,
}

/// The shortest environment value that is redacted. Shorter values (`1`, `true`, `zsh`) are
/// everywhere in ordinary text and say nothing about the user.
pub const MIN_ENV_VALUE_CHARS: usize = 6;

/// The shortest user name that is redacted.
const MIN_USER_NAME_CHARS: usize = 2;

impl Redactor {
    /// A redactor that replaces nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Redacts the home directory as `~`, and its last part as the user's name.
    pub fn home(mut self, home: &Path) -> Self {
        self.add_path(home, "~");
        if let Some(name) = home.to_str().and_then(|h| path_segments(h).last()) {
            self = self.user(name);
        }
        self
    }

    /// Redacts `path` as `<repo>`.
    pub fn repository(mut self, path: &Path) -> Self {
        self.add_path(path, "<repo>");
        self
    }

    /// Redacts the working directory as `<cwd>`.
    pub fn working_dir(mut self, path: &Path) -> Self {
        self.add_path(path, "<cwd>");
        self
    }

    /// Redacts `name` where it stands alone.
    pub fn user(mut self, name: &str) -> Self {
        let name = name.trim();
        if name.chars().count() >= MIN_USER_NAME_CHARS && !self.words.iter().any(|w| w == name) {
            self.words.push(name.to_string());
        }
        self
    }

    /// Redacts the value of the environment variable `name`.
    pub fn env_value(mut self, name: &str, value: &str) -> Self {
        // A value of several lines (a key, a certificate) is redacted line by line too: a
        // message quotes a line more often than the whole.
        for part in std::iter::once(value).chain(value.lines()) {
            let part = part.trim();
            if part.chars().count() >= MIN_ENV_VALUE_CHARS {
                self.add_literal(part, &format!("<env:{name}>"));
            }
        }
        self
    }

    /// What the running process has to hide: the home directory, the user's name, the working
    /// directory and the environment.
    pub fn from_process() -> Self {
        let mut redactor = Self::new();
        if let Some(home) = dirs::home_dir() {
            redactor = redactor.home(&home);
        }
        for var in ["USER", "USERNAME", "LOGNAME"] {
            if let Some(name) = std::env::var_os(var).and_then(|v| v.into_string().ok()) {
                redactor = redactor.user(&name);
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            redactor = redactor.working_dir(&cwd);
        }
        for (name, value) in std::env::vars_os() {
            if let (Some(name), Some(value)) = (name.to_str(), value.to_str()) {
                redactor = redactor.env_value(name, value);
            }
        }
        redactor
    }

    fn add_path(&mut self, path: &Path, replacement: &str) {
        let Some(text) = path.to_str() else {
            return;
        };
        if path_segments(text).count() < 2 {
            return;
        }
        let text = text.trim_end_matches(['/', '\\']);
        self.add_literal(text, replacement);
        if text.contains('\\') {
            self.add_literal(&text.replace('\\', "\\\\"), replacement);
            self.add_literal(&text.replace('\\', "/"), replacement);
        }
    }

    fn add_literal(&mut self, literal: &str, replacement: &str) {
        if literal.is_empty() || self.literals.iter().any(|(l, _)| l == literal) {
            return;
        }
        self.literals
            .push((literal.to_string(), replacement.to_string()));
        // The longest first, so a path inside another is replaced before the one around it;
        // a stable sort keeps the first added (the home directory) ahead of an equal one.
        self.literals
            .sort_by_key(|(l, _)| std::cmp::Reverse(l.len()));
    }

    /// `text` with everything this redactor knows replaced.
    pub fn redact(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (literal, replacement) in &self.literals {
            if out.contains(literal.as_str()) {
                out = out.replace(literal.as_str(), replacement);
            }
        }
        for word in &self.words {
            out = replace_word(&out, word, "<user>");
        }
        out
    }
}

/// The parts of a path written as text, below its root and drive, whichever separator it was
/// written with: the same answer for a Windows path on every platform.
fn path_segments(text: &str) -> impl Iterator<Item = &str> {
    text.split(['/', '\\'])
        .enumerate()
        .filter(|(index, part)| {
            !part.is_empty() && !(*index == 0 && part.len() == 2 && part.ends_with(':'))
        })
        .map(|(_, part)| part)
}

/// `text` with every `word` that stands alone (no letter or digit right before or after it)
/// replaced by `replacement`.
fn replace_word(text: &str, word: &str, replacement: &str) -> String {
    if word.is_empty() || !text.contains(word) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (start, found) in text.match_indices(word) {
        if start < copied {
            continue;
        }
        let end = start + found.len();
        let before = text.get(..start).and_then(|t| t.chars().next_back());
        let after = text.get(end..).and_then(|t| t.chars().next());
        let alone =
            !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric);
        if alone {
            out.push_str(text.get(copied..start).unwrap_or_default());
            out.push_str(replacement);
            copied = end;
        }
    }
    out.push_str(text.get(copied..).unwrap_or_default());
    out
}

/// The repositories opened in this process, for redaction. Filled by [`note_repository`].
fn noted_repositories() -> &'static Mutex<Vec<PathBuf>> {
    static NOTED: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    NOTED.get_or_init(|| Mutex::new(Vec::new()))
}

/// Remembers that the repository at `path` was opened, so a report written later replaces its
/// path: as given, made absolute, and with its links resolved. Called where a review is opened,
/// for every frontend, off any UI thread (resolving the links reads the file system).
pub fn note_repository(path: &Path) {
    let mut paths = vec![path.to_path_buf()];
    if let Ok(absolute) = std::path::absolute(path) {
        paths.push(absolute);
    }
    if let Ok(canonical) = std::fs::canonicalize(path) {
        // A text can have the path in either form.
        paths.push(crate::paths::plain(canonical.clone()));
        paths.push(canonical);
    }
    note_paths(paths);
}

/// Remembers a repository path as given, without touching the file system: for a caller on a
/// UI thread (the list of recent repositories) or before anything is opened (`--repo`).
pub fn note_repository_path(path: &Path) {
    note_paths(vec![path.to_path_buf()]);
}

fn note_paths(paths: Vec<PathBuf>) {
    let mut noted = match noted_repositories().lock() {
        Ok(noted) => noted,
        Err(poisoned) => poisoned.into_inner(),
    };
    // The one noted last goes to the end, so it is the last to make room for others.
    for path in paths {
        noted.retain(|p| p != &path);
        noted.push(path);
    }
    let excess = noted.len().saturating_sub(MAX_NOTED_REPOSITORIES);
    noted.drain(..excess);
}

// ----- The report -------------------------------------------------------------------------------

/// What a report is made of, before redaction.
#[derive(Clone, Debug)]
pub struct PanicFacts {
    /// The binary: `glintdiff` or `glintdiff-gui`.
    pub app: String,
    pub version: String,
    /// The commit the build was made from, when the build knows it.
    pub commit: Option<String>,
    pub os: String,
    pub arch: String,
    pub time: DateTime<Utc>,
    pub thread: String,
    /// `file:line:column`.
    pub location: Option<String>,
    pub message: String,
    pub backtrace: String,
}

/// The commit of this build, when it was built with one (`GLINTDIFF_GIT_SHA`).
fn build_commit() -> Option<String> {
    (crate::APP_GIT_SHA != "dev").then(|| crate::APP_GIT_SHA.to_string())
}

/// The text of the report on `facts`, redacted by `redactor` and at most [`MAX_REPORT_BYTES`]
/// long. The lines of the header that GlintDiff writes itself (app, version, commit, system,
/// time) are not redacted: they say nothing about the user.
pub fn format_report(facts: &PanicFacts, redactor: &Redactor) -> String {
    // Each part is bounded, then redacted, then cut to its size: redacting first means a cut
    // never leaves half of a path or a name behind, bounding first that a huge message does not
    // cost the panicking thread much.
    let bounded = |text: &str, max: usize| -> String {
        let redacted = redactor.redact(cut(text, max * 4));
        cut(&redacted, max).to_string()
    };
    let message = bounded(
        &scrub_message(cut(&facts.message, MAX_MESSAGE_BYTES * 4)),
        MAX_MESSAGE_BYTES,
    );
    let thread = bounded(&facts.thread, 256);
    let location = facts
        .location
        .as_deref()
        .map(|l| bounded(l, 1024))
        .unwrap_or_else(|| "unknown".to_string());
    let mut head = String::new();
    head.push_str("GlintDiff crash report\n\n");
    head.push_str(&format!("App: {} {}\n", facts.app, facts.version));
    if let Some(commit) = &facts.commit {
        head.push_str(&format!("Commit: {commit}\n"));
    }
    head.push_str(&format!("System: {} {}\n", facts.os, facts.arch));
    head.push_str(&format!(
        "Time: {}\n",
        facts.time.format("%Y-%m-%d %H:%M:%S UTC")
    ));
    head.push_str(&format!("Thread: {thread}\n"));
    head.push_str(&format!("Location: {location}\n\n"));
    head.push_str("Message:\n");
    head.push_str(message.trim_end());
    head.push_str("\n\nBacktrace:\n");

    let room = MAX_REPORT_BYTES.saturating_sub(head.len() + 64);
    // Bounded at a line, redacted, and only then cut to fit (see above).
    let backtrace = cut(&facts.backtrace, MAX_REPORT_BYTES * 4);
    let backtrace = match backtrace.len() < facts.backtrace.len() {
        true => backtrace
            .rfind('\n')
            .and_then(|n| backtrace.get(..n))
            .unwrap_or(backtrace),
        false => backtrace,
    };
    let backtrace = redactor.redact(backtrace);
    let mut report = head;
    if backtrace.len() > room {
        let kept = cut(&backtrace, room);
        let kept = kept.rfind('\n').and_then(|n| kept.get(..n)).unwrap_or(kept);
        report.push_str(kept);
        report.push_str("\n[the rest of the backtrace was left out]\n");
    } else {
        report.push_str(backtrace.trim_end());
        report.push('\n');
    }
    report
}

/// A panic message without the text the standard library quotes in it: the string a bad slice
/// was taken from (`` of `…` ``, `` when slicing `…` ``) and the bytes of a failed UTF-8
/// conversion (`bytes: [..]`). In GlintDiff those are lines of a file. Everything else in a
/// message is kept.
fn scrub_message(message: &str) -> String {
    let mut out = message.to_string();
    for marker in [" of `", "when slicing `"] {
        if let Some(start) = out.find(marker)
            && let Some(end) = out.rfind('`')
        {
            let open = start + marker.len();
            if end >= open {
                out.replace_range(open..end, "<text>");
            }
        }
    }
    while let Some(start) = out.find("bytes: [") {
        let open = start + "bytes: [".len();
        let Some(len) = out.get(open..).and_then(|rest| rest.find(']')) else {
            out.truncate(open);
            out.push_str("..]");
            break;
        };
        if out.get(open..open + len) == Some("..") {
            break;
        }
        out.replace_range(open..open + len, "..");
    }
    out
}

/// `text` cut to at most `max` bytes, on a character boundary.
fn cut(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    text.get(..text.floor_char_boundary(max))
        .unwrap_or_default()
}

fn panic_message(info: &PanicHookInfo<'_>) -> String {
    if let Some(text) = info.payload().downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = info.payload().downcast_ref::<String>() {
        text.clone()
    } else {
        "(the panic carried no message)".to_string()
    }
}

// ----- Files ------------------------------------------------------------------------------------

/// A report's file name, taken apart: `crash-<time>-<pid>-<seq>-<app>.txt`, with `.read.txt`
/// at its end once it was seen.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ReportName {
    time: String,
    pid: u64,
    seq: u64,
    app: String,
    read: bool,
}

impl ReportName {
    fn parse(name: &str) -> Option<Self> {
        let rest = name.strip_prefix(REPORT_PREFIX)?;
        let mut parts = rest.splitn(4, '-');
        let time = parts.next()?;
        let pid = parts.next()?.parse().ok()?;
        let seq = parts.next()?.parse().ok()?;
        let tail = parts.next()?;
        let (app, read) = match tail.strip_suffix(READ_SUFFIX) {
            Some(app) => (app, true),
            None => (tail.strip_suffix(UNREAD_SUFFIX)?, false),
        };
        let valid_time = time.len() == 19 && time.bytes().all(|b| b.is_ascii_alphanumeric());
        let valid_app = !app.is_empty()
            && app
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        (valid_time && valid_app).then(|| Self {
            time: time.to_string(),
            pid,
            seq,
            app: app.to_string(),
            read,
        })
    }

    fn file_name(&self) -> String {
        format!(
            "{REPORT_PREFIX}{}-{}-{}-{}{}",
            self.time,
            self.pid,
            self.seq,
            self.app,
            if self.read {
                READ_SUFFIX
            } else {
                UNREAD_SUFFIX
            }
        )
    }

    /// The order reports were written in, read or not.
    fn age_key(&self) -> (&str, u64, u64) {
        (&self.time, self.pid, self.seq)
    }
}

/// The reports in `dir`, oldest first, by their names. At most [`MAX_DIR_ENTRIES`] entries
/// are looked at.
fn list_reports(dir: &Path) -> Vec<(PathBuf, ReportName)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut reports: Vec<(PathBuf, ReportName)> = entries
        .take(MAX_DIR_ENTRIES)
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = ReportName::parse(entry.file_name().to_str()?)?;
            Some((entry.path(), name))
        })
        .collect();
    reports.sort_by(|a, b| a.1.age_key().cmp(&b.1.age_key()));
    reports
}

/// Creates `dir` readable by its owner only.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Writes `text` as a new unread report of `app` into `dir`, then deletes the oldest reports
/// beyond [`MAX_REPORTS`]. Returns the report's path.
pub fn write_report(
    dir: &Path,
    app: &str,
    text: &str,
    now: DateTime<Utc>,
) -> std::io::Result<PathBuf> {
    create_private_dir(dir)?;
    let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let name = ReportName {
        time: now.format("%Y%m%dT%H%M%S%3fZ").to_string(),
        pid,
        seq,
        app: app.to_string(),
        read: false,
    };
    let path = dir.join(name.file_name());
    let temp = dir.join(format!("{TEMP_PREFIX}{pid}-{seq}"));
    let written = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        // A file of that name was left by a process that had this process's id and was
        // killed while it wrote: it is nobody's any more.
        let mut out = match options.open(&temp) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = std::fs::remove_file(&temp);
                options.open(&temp)?
            }
            other => other?,
        };
        out.write_all(cut(text, MAX_REPORT_BYTES).as_bytes())?;
        Ok(())
    })();
    if let Err(e) = written.and_then(|()| std::fs::rename(&temp, &path)) {
        let _ = std::fs::remove_file(&temp);
        return Err(e);
    }
    prune(dir);
    Ok(path)
}

/// Deletes the oldest reports beyond [`MAX_REPORTS`], and temporary files a write left behind.
fn prune(dir: &Path) {
    let reports = list_reports(dir);
    let excess = reports.len().saturating_sub(MAX_REPORTS);
    for (path, _) in reports.iter().take(excess) {
        let _ = std::fs::remove_file(path);
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.take(MAX_DIR_ENTRIES).flatten() {
        let stale = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(TEMP_PREFIX))
            && entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| SystemTime::now().duration_since(m).ok())
                .is_some_and(|age| age > STALE_TEMP_AGE);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// A report read from the crash directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrashReport {
    pub path: PathBuf,
    pub text: String,
}

/// The reports of `app` in `dir` that were not seen yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnreadReports {
    /// The newest, read in full.
    pub newest: Option<CrashReport>,
    /// The earlier ones, by path only.
    pub earlier: Vec<PathBuf>,
}

impl UnreadReports {
    /// Every path of these reports, the newest first.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.newest
            .iter()
            .map(|r| r.path.clone())
            .chain(self.earlier.iter().cloned())
            .collect()
    }
}

/// Reads a report file: a regular file (not a link) of at most [`MAX_REPORT_BYTES`].
fn read_report(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_REPORT_BYTES as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_REPORT_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The reports `app` wrote into `dir` that nobody has seen. A file that cannot be read is
/// skipped.
pub fn unread_reports(dir: &Path, app: &str) -> UnreadReports {
    let mut unread: Vec<PathBuf> = list_reports(dir)
        .into_iter()
        .filter(|(_, name)| !name.read && name.app == app)
        .map(|(path, _)| path)
        .collect();
    unread.reverse();
    let mut found = UnreadReports::default();
    for path in unread {
        if found.newest.is_none() {
            if let Some(text) = read_report(&path) {
                found.newest = Some(CrashReport { path, text });
            }
        } else {
            found.earlier.push(path);
        }
    }
    found
}

/// Marks the report at `path` as seen, so it is not offered again. A report that is already
/// marked, or gone, is no error.
pub fn mark_read(path: &Path) -> std::io::Result<()> {
    let Some(name) = path
        .file_name()
        .and_then(OsStr::to_str)
        .and_then(ReportName::parse)
    else {
        return Ok(());
    };
    if name.read {
        return Ok(());
    }
    let read = ReportName { read: true, ..name };
    let target = path.with_file_name(read.file_name());
    match std::fs::rename(path, target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Marks each report at `paths` as seen, on a thread of its own: for a caller that must not
/// wait for the file system.
pub fn mark_read_in_background(paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let mark = move || {
        for path in &paths {
            let _ = mark_read(path);
        }
    };
    let _ = thread::Builder::new()
        .name("glintdiff-crash-read".to_string())
        .spawn(mark);
}

// ----- The notice on the next start --------------------------------------------------------------

/// What the user is told after a crash of an earlier run, shared by both frontends: the report,
/// how many earlier unread ones came with it, the sentences and the actions. A frontend draws it
/// (the desktop app's notice and dialog, the TUI's banner line and overlay) and runs what an
/// action asks for (put text on the clipboard, open an address, mark files read); it decides
/// nothing about the reports itself.
///
/// The first action of any kind (view, copy, report, dismiss) marks every report of the notice
/// read ([`Self::take_paths_to_mark`] gives them once), so the next start does not offer them
/// again. The notice itself stays until it is dismissed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrashNotice {
    report: CrashReport,
    earlier: Vec<PathBuf>,
    marked: bool,
}

/// What the status line says after Copy Report.
pub const COPIED_MESSAGE: &str = "Copied the crash report.";

/// What the status line says after Report on GitHub.
pub const OPENED_MESSAGE: &str = "Opened a new GitHub issue in the browser with the report in its \
    address, which goes to github.com. It is posted only when you submit it.";

/// What the view of a report says under it.
pub const REDACTION_NOTE: &str = "Home folder, repository paths, your user name and environment \
    values were replaced before the report was saved. Read it before you share it: the message \
    is what the program wrote and can still hold names it used.";

impl CrashNotice {
    /// The notice for the unread reports found, when there is one.
    pub fn new(found: UnreadReports) -> Option<Self> {
        Some(Self {
            report: found.newest?,
            earlier: found.earlier,
            marked: false,
        })
    }

    /// The newest unread report.
    pub fn report(&self) -> &CrashReport {
        &self.report
    }

    /// How many earlier unread reports came with it.
    pub fn earlier(&self) -> usize {
        self.earlier.len()
    }

    /// The notice's sentence.
    pub fn sentence(&self) -> String {
        let earlier = match self.earlier.len() {
            0 => String::new(),
            1 => " (and once before)".to_string(),
            n => format!(" (and {n} times before)"),
        };
        format!(
            "GlintDiff hit an unexpected error last time{earlier}. A crash report was saved on \
             this computer; nothing has been sent."
        )
    }

    /// The address of a new GitHub issue with the report in it ([`issue_url`]).
    pub fn issue_url(&self) -> String {
        issue_url(&self.report.text)
    }

    /// The reports to mark read, the first time an action asks; empty after that.
    pub fn take_paths_to_mark(&mut self) -> Vec<PathBuf> {
        if self.marked {
            return Vec::new();
        }
        self.marked = true;
        std::iter::once(self.report.path.clone())
            .chain(self.earlier.iter().cloned())
            .collect()
    }

    /// A notice that was already handled, for a picture that must not mark anything (a scene).
    pub fn handled(mut self) -> Self {
        self.marked = true;
        self
    }
}

/// The report of the crash scenes of both apps: neutral paths, nothing of whoever renders it.
const SCENE_REPORT: &str = "GlintDiff crash report

App: {app} 0.4.0
Commit: 1a2b3c4
System: macos aarch64
Time: 2026-12-03 10:15:00 UTC
Thread: glintdiff-worker
Location: crates/glintdiff-core/src/diff.rs:812:27

Message:
index out of range: the len is 3 but the index is 7 in <repo>/src/pricing.rs

Backtrace:
   0: std::panicking::begin_panic_handler
   1: core::panicking::panic_bounds_check
   2: glintdiff_core::diff::build_rows
             at ./crates/glintdiff-core/src/diff.rs:812:27
   3: glintdiff_core::worker::Worker::load_file
             at ./crates/glintdiff-core/src/worker.rs:402:22
   4: std::thread::lifecycle::spawn_unchecked
";

/// The notice the crash scenes of both apps show for `app`: a made-up report at a made-up path,
/// already handled, so a scene never renames a file.
pub fn scene_notice(app: &str) -> CrashNotice {
    let path = if cfg!(windows) {
        format!(
            r"C:\Users\dev\AppData\Local\glintdiff\crashes\crash-20261203T101500000Z-4242-0-{app}.txt"
        )
    } else {
        format!(
            "/home/dev/.local/state/glintdiff/crashes/crash-20261203T101500000Z-4242-0-{app}.txt"
        )
    };
    CrashNotice {
        report: CrashReport {
            path: PathBuf::from(path),
            text: SCENE_REPORT.replace("{app}", app),
        },
        earlier: Vec::new(),
        marked: true,
    }
}

// ----- Reporting on GitHub ------------------------------------------------------------------------

/// The address of a new issue on GlintDiff's GitHub repository with `report` in its body,
/// at most [`MAX_ISSUE_URL_CHARS`] long: a report that does not fit is cut at a line, and the
/// body says so. The title names the app and version only, never the message.
pub fn issue_url(report: &str) -> String {
    let app_line = report
        .lines()
        .find_map(|line| line.strip_prefix("App: "))
        .unwrap_or("GlintDiff");
    let title = format!("Crash report: {}", cut(app_line, 80));
    let intro = "GlintDiff hit an unexpected error. The report below was written on my computer \
                 and redacted before it was shown to me.\n\n```text\n";
    let outro = "\n```\n";
    let note = "\n[cut to fit the address: the full report is in the file on my computer]";
    let base = format!(
        "{}/issues/new?title={}&body=",
        crate::APP_REPO_URL,
        percent_encode(&title)
    );
    let fixed = base.len() + percent_encode(intro).len() + percent_encode(outro).len();
    let room = MAX_ISSUE_URL_CHARS.saturating_sub(fixed);
    let mut body = report.trim_end().to_string();
    if percent_encode(&body).len() > room {
        let room = room.saturating_sub(percent_encode(note).len());
        let mut used = 0;
        let mut end = 0;
        for (index, ch) in body.char_indices() {
            let mut buf = [0u8; 4];
            let width = percent_encode(ch.encode_utf8(&mut buf)).len();
            if used + width > room {
                break;
            }
            used += width;
            end = index + ch.len_utf8();
        }
        let kept = body.get(..end).unwrap_or_default();
        let kept = kept.rfind('\n').and_then(|n| kept.get(..n)).unwrap_or(kept);
        body = format!("{kept}{note}");
    }
    format!(
        "{base}{}{}{}",
        percent_encode(intro),
        percent_encode(&body),
        percent_encode(outro)
    )
}

/// `text` percent-encoded for a query value: everything but the unreserved characters of
/// RFC 3986 is written as `%XX` per byte.
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

// ----- The hook ---------------------------------------------------------------------------------

/// What the hook needs, fixed when it is installed.
struct Guard {
    app: &'static str,
    dir: Option<PathBuf>,
    restore: Option<fn()>,
    redactor: Redactor,
}

/// Installs the crash guard for the binary `app`: see the module documentation. `dir` is the
/// crash directory (none: nothing is written), `restore` gives the terminal back and must
/// itself do nothing when the app does not hold the terminal. Installs once per process; a
/// second call does nothing.
pub fn install(app: &'static str, dir: Option<PathBuf>, restore: Option<fn()>) {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    if INSTALLED.set(()).is_err() {
        return;
    }
    let guard = Guard {
        app,
        dir,
        restore,
        redactor: Redactor::from_process(),
    };
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(restore) = guard.restore {
            restore();
        }
        previous(info);
        note_last_report(None);
        let Some(dir) = &guard.dir else {
            return;
        };
        if REPORTS_THIS_RUN.fetch_add(1, Ordering::SeqCst) >= MAX_REPORTS_PER_RUN {
            return;
        }
        let text = format_report(&facts(guard.app, info), &redactor_now(&guard.redactor));
        if let Ok(path) = write_report(dir, guard.app, &text, Utc::now()) {
            if let Ok(mut written) = written_this_run().try_lock() {
                written.push(path.clone());
            }
            note_last_report(Some(path.clone()));
            let line = format!(
                "{}: a crash report was saved to {}\n",
                guard.app,
                guard.redactor.redact(&path.display().to_string())
            );
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
    }));
}

/// The redactor fixed at install time plus the repositories opened since, when the list can
/// be had without waiting.
fn redactor_now(base: &Redactor) -> Redactor {
    let mut redactor = base.clone();
    if let Ok(noted) = noted_repositories().try_lock() {
        for path in noted.iter() {
            redactor = redactor.repository(path);
        }
    }
    redactor
}

fn facts(app: &str, info: &PanicHookInfo<'_>) -> PanicFacts {
    let current = thread::current();
    PanicFacts {
        app: app.to_string(),
        version: crate::APP_VERSION.to_string(),
        commit: build_commit(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        time: Utc::now(),
        thread: current.name().unwrap_or("unnamed").to_string(),
        location: info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())),
        message: panic_message(info),
        backtrace: Backtrace::force_capture().to_string(),
    }
}

// ----- The check on start -----------------------------------------------------------------------

/// Looks for unread reports on a thread of its own, for a caller that must not wait for the
/// file system (a window).
pub struct CrashCheck {
    answer: mpsc::Receiver<UnreadReports>,
    notify: Arc<OnceLock<WorkerNotify>>,
}

impl CrashCheck {
    /// Starts looking for the unread reports of `app` in `dir`. `notify`, when given, is called
    /// on the thread once the answer is there.
    pub fn start(dir: PathBuf, app: &'static str, notify: Option<WorkerNotify>) -> Self {
        let (tx, answer) = mpsc::channel();
        let slot = Arc::new(OnceLock::new());
        if let Some(notify) = notify {
            let _ = slot.set(notify);
        }
        let thread_notify = Arc::clone(&slot);
        let _ = thread::Builder::new()
            .name("glintdiff-crash-check".to_string())
            .spawn(move || {
                if tx.send(unread_reports(&dir, app)).is_ok()
                    && let Some(notify) = thread_notify.get()
                {
                    notify();
                }
            });
        Self {
            answer,
            notify: slot,
        }
    }

    /// Has `notify` called once the answer is there, and once now in case it already is.
    pub fn set_notify(&self, notify: WorkerNotify) {
        let _ = self.notify.set(notify.clone());
        notify();
    }

    /// The answer, once it has arrived. `Some` once only.
    pub fn poll(&self) -> Option<UnreadReports> {
        self.answer.try_recv().ok()
    }

    /// Waits for the answer: for a caller that shows the result (a test).
    pub fn wait(self) -> UnreadReports {
        self.answer.recv().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn facts(message: &str, backtrace: &str) -> PanicFacts {
        PanicFacts {
            app: "glintdiff-gui".to_string(),
            version: "1.2.3".to_string(),
            commit: Some("abc1234".to_string()),
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            time: Utc.with_ymd_and_hms(2026, 3, 4, 5, 6, 7).unwrap(),
            thread: "main".to_string(),
            location: Some("crates/glintdiff-gui/src/views.rs:10:5".to_string()),
            message: message.to_string(),
            backtrace: backtrace.to_string(),
        }
    }

    fn redactor() -> Redactor {
        Redactor::new()
            .home(Path::new("/home/alex"))
            .repository(Path::new("/srv/work/example-app"))
            .repository(Path::new("/home/alex/src/acme-platform"))
            .working_dir(Path::new("/srv/work"))
            .env_value("API_TOKEN", "ghp_secretsecret")
            .env_value("SHLVL", "1")
    }

    #[test]
    fn a_report_has_the_facts_in_a_fixed_order() {
        let report = format_report(
            &facts("index out of bounds", "   0: std::panicking::begin\n"),
            &Redactor::new(),
        );
        assert_eq!(
            report,
            "GlintDiff crash report\n\n\
             App: glintdiff-gui 1.2.3\n\
             Commit: abc1234\n\
             System: linux x86_64\n\
             Time: 2026-03-04 05:06:07 UTC\n\
             Thread: main\n\
             Location: crates/glintdiff-gui/src/views.rs:10:5\n\n\
             Message:\nindex out of bounds\n\n\
             Backtrace:\n   0: std::panicking::begin\n"
        );
    }

    #[test]
    fn redaction_hides_home_repositories_user_and_environment() {
        let text = "failed to open /home/alex/src/acme-platform/src/main.rs for alex \
                    (token ghp_secretsecret) in /srv/work/example-app/.git and /srv/work/other \
                    at /home/alex/.cargo/registry/src/x.rs; alexandria stays; SHLVL 1 stays";
        assert_eq!(
            redactor().redact(text),
            "failed to open <repo>/src/main.rs for <user> \
             (token <env:API_TOKEN>) in <repo>/.git and <cwd>/other \
             at ~/.cargo/registry/src/x.rs; alexandria stays; SHLVL 1 stays"
        );
    }

    #[test]
    fn windows_paths_are_redacted_as_written_and_as_debug_output() {
        let r = Redactor::new().home(Path::new(r"C:\Users\alex"));
        assert_eq!(
            r.redact(r#"at C:\Users\alex\src and "C:\\Users\\alex\\src" and C:/Users/alex/x"#),
            r#"at ~\src and "~\\src" and ~/x"#
        );
    }

    #[test]
    fn short_paths_and_short_names_are_not_redacted() {
        let r = Redactor::new()
            .home(Path::new("/root"))
            .working_dir(Path::new("/"))
            .user("a");
        assert_eq!(r.redact("/root/x / a b"), "/<user>/x / a b");
    }

    #[test]
    fn every_part_from_the_program_is_redacted_and_the_message_is_capped() {
        let mut f = facts(
            &format!("/home/alex/secret {}", "x".repeat(MAX_MESSAGE_BYTES * 2)),
            "   0: /home/alex/src/acme-platform/src/lib.rs:1\n",
        );
        f.thread = "worker for /home/alex".to_string();
        f.location = Some("/home/alex/.cargo/registry/src/y.rs:1:1".to_string());
        let report = format_report(&f, &redactor());
        assert!(!report.contains("/home/alex"), "{report}");
        assert!(!report.contains("alex"));
        assert!(report.contains("Thread: worker for ~\n"));
        assert!(report.contains("Location: ~/.cargo/registry/src/y.rs:1:1\n"));
        assert!(report.contains("0: <repo>/src/lib.rs:1"));
        assert!(report.len() < MAX_MESSAGE_BYTES + 1024);
    }

    #[test]
    fn a_long_backtrace_is_cut_at_a_line_to_fit_the_cap() {
        let backtrace: String = (0..20_000).map(|i| format!("  {i}: frame é\n")).collect();
        let report = format_report(&facts("boom", &backtrace), &Redactor::new());
        assert!(report.len() <= MAX_REPORT_BYTES);
        assert!(report.ends_with("\n[the rest of the backtrace was left out]\n"));
        assert!(report.contains("  0: frame é\n"));
    }

    #[test]
    fn a_word_is_replaced_only_where_it_stands_alone() {
        assert_eq!(
            replace_word("dev dev-x devx xdev (dev)", "dev", "<u>"),
            "<u> <u>-x devx xdev (<u>)"
        );
        assert_eq!(replace_word("ééé", "é", "e"), "ééé");
        assert_eq!(replace_word("é é", "é", "e"), "e e");
    }

    fn scratch() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn at(second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 4, 5, 6, second).unwrap()
    }

    #[test]
    fn a_report_is_written_owner_only_and_found_unread_until_marked() {
        let tmp = scratch();
        let dir = tmp.path().join("state").join("crashes");
        let path = write_report(&dir, "glintdiff-gui", "report one", at(1)).unwrap();
        assert!(path.starts_with(&dir));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // Another app's report is not offered by this one.
        write_report(&dir, "glintdiff", "tui report", at(2)).unwrap();
        let second = write_report(&dir, "glintdiff-gui", "report two", at(3)).unwrap();

        let unread = unread_reports(&dir, "glintdiff-gui");
        let newest = unread.newest.clone().unwrap();
        assert_eq!(newest.path, second);
        assert_eq!(newest.text, "report two");
        assert_eq!(unread.earlier, vec![path.clone()]);
        assert_eq!(
            unread_reports(&dir, "glintdiff").newest.unwrap().text,
            "tui report"
        );

        for p in unread.paths() {
            mark_read(&p).unwrap();
            // Twice is no error, and neither is a file that is gone.
            mark_read(&p).unwrap();
        }
        assert_eq!(
            unread_reports(&dir, "glintdiff-gui"),
            UnreadReports::default()
        );
        // Kept, as read.
        assert_eq!(list_reports(&dir).len(), 3);
        // No temporary file is left behind.
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(
            names.iter().all(|n| n.starts_with(REPORT_PREFIX)),
            "{names:?}"
        );
    }

    #[test]
    fn the_oldest_reports_are_pruned_to_the_cap() {
        let tmp = scratch();
        let dir = tmp.path();
        let first = write_report(dir, "glintdiff", "first", at(0)).unwrap();
        mark_read(&first).unwrap();
        for second in 1..=(MAX_REPORTS as u32 + 4) {
            write_report(dir, "glintdiff-gui", &format!("r{second}"), at(second)).unwrap();
        }
        let reports = list_reports(dir);
        assert_eq!(reports.len(), MAX_REPORTS);
        let unread = unread_reports(dir, "glintdiff-gui");
        assert_eq!(unread.newest.unwrap().text, format!("r{}", MAX_REPORTS + 4));
        assert_eq!(unread.earlier.len(), MAX_REPORTS - 1);
        // The oldest went first, read or not.
        assert!(unread_reports(dir, "glintdiff").newest.is_none());
        assert!(!dir.join(first.file_name().unwrap()).exists());
    }

    #[test]
    fn files_that_are_not_reports_are_left_alone_and_never_read() {
        let tmp = scratch();
        let dir = tmp.path();
        std::fs::write(dir.join("notes.txt"), "mine").unwrap();
        std::fs::write(dir.join("crash-bad.txt"), "not ours").unwrap();
        // A file with a report's name that is too large is not read.
        let big = ReportName {
            time: "20260304T050600000Z".to_string(),
            pid: 1,
            seq: 1,
            app: "glintdiff-gui".to_string(),
            read: false,
        };
        std::fs::write(dir.join(big.file_name()), "x".repeat(MAX_REPORT_BYTES + 1)).unwrap();
        assert_eq!(unread_reports(dir, "glintdiff-gui").newest, None);
        for _ in 0..MAX_REPORTS + 2 {
            write_report(dir, "glintdiff", "r", at(9)).unwrap();
        }
        assert!(dir.join("notes.txt").exists());
        assert!(dir.join("crash-bad.txt").exists());
    }

    #[test]
    fn report_names_round_trip() {
        let name = ReportName {
            time: "20260304T050607123Z".to_string(),
            pid: 42,
            seq: 7,
            app: "glintdiff-gui".to_string(),
            read: false,
        };
        let file = name.file_name();
        assert_eq!(file, "crash-20260304T050607123Z-42-7-glintdiff-gui.txt");
        assert_eq!(ReportName::parse(&file), Some(name.clone()));
        let read = ReportName { read: true, ..name };
        assert_eq!(ReportName::parse(&read.file_name()), Some(read));
        assert_eq!(ReportName::parse("crash-x-1-1-a.txt"), None);
        assert_eq!(
            ReportName::parse("crash-20260304T050607123Z-1-1-../a.txt"),
            None
        );
    }

    #[test]
    fn the_check_finds_the_reports_on_its_own_thread() {
        let tmp = scratch();
        write_report(tmp.path(), "glintdiff-gui", "found", at(1)).unwrap();
        let check = CrashCheck::start(tmp.path().to_path_buf(), "glintdiff-gui", None);
        assert_eq!(check.wait().newest.unwrap().text, "found");
        let missing = CrashCheck::start(tmp.path().join("none"), "glintdiff-gui", None);
        assert_eq!(missing.wait(), UnreadReports::default());
    }

    fn decode(text: &str) -> String {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap());
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn the_issue_url_carries_the_report_and_fits() {
        let report = format_report(&facts("boom & <done>", "   0: frame\n"), &Redactor::new());
        let url = issue_url(&report);
        assert!(url.starts_with("https://github.com/niklasfp/glintdiff/issues/new?title="));
        assert!(url.is_ascii());
        let (head, body) = url.split_once("&body=").unwrap();
        assert_eq!(
            decode(head.split_once("title=").unwrap().1),
            "Crash report: glintdiff-gui 1.2.3"
        );
        let body = decode(body);
        assert!(body.contains("```text\nGlintDiff crash report\n"));
        assert!(body.contains("boom & <done>"));
        assert!(!body.contains("cut to fit"));

        let long: String = (0..5_000).map(|i| format!("  {i}: frame ü\n")).collect();
        let report = format_report(&facts("boom", &long), &Redactor::new());
        let url = issue_url(&report);
        assert!(url.len() <= MAX_ISSUE_URL_CHARS, "{}", url.len());
        let body = decode(url.split_once("&body=").unwrap().1);
        assert!(body.contains("[cut to fit the address"));
        assert!(body.ends_with("\n```\n"));
        assert!(body.contains("Message:\nboom\n"));
    }

    #[test]
    fn the_notice_names_earlier_reports_and_marks_them_once() {
        assert_eq!(CrashNotice::new(UnreadReports::default()), None);
        let report = CrashReport {
            path: PathBuf::from("/s/crash-new.txt"),
            text: "App: glintdiff 1.0\n".to_string(),
        };
        let mut notice = CrashNotice::new(UnreadReports {
            newest: Some(report.clone()),
            earlier: vec![PathBuf::from("/s/crash-old.txt")],
        })
        .unwrap();
        assert_eq!(notice.report(), &report);
        assert_eq!(notice.earlier(), 1);
        assert!(
            notice
                .sentence()
                .starts_with("GlintDiff hit an unexpected error last time (and once before). ")
        );
        assert!(
            notice
                .issue_url()
                .contains("title=Crash%20report%3A%20glintdiff%201.0")
        );
        assert_eq!(
            notice.take_paths_to_mark(),
            vec![
                PathBuf::from("/s/crash-new.txt"),
                PathBuf::from("/s/crash-old.txt")
            ]
        );
        assert!(notice.take_paths_to_mark().is_empty());
        let single = CrashNotice::new(UnreadReports {
            newest: Some(report),
            earlier: Vec::new(),
        })
        .unwrap();
        assert!(single.sentence().ends_with("nothing has been sent."));
        assert!(single.handled().take_paths_to_mark().is_empty());
    }

    #[test]
    fn text_the_standard_library_quotes_in_a_message_is_left_out() {
        assert_eq!(
            scrub_message(
                "byte index 5 is not a char boundary; it is inside 'é' (bytes 4..6) of `let secret = 1;`[...]"
            ),
            "byte index 5 is not a char boundary; it is inside 'é' (bytes 4..6) of `<text>`[...]"
        );
        assert_eq!(
            scrub_message("begin <= end (4 <= 2) when slicing `fn main() {}`"),
            "begin <= end (4 <= 2) when slicing `<text>`"
        );
        assert_eq!(
            scrub_message(
                "called `Result::unwrap()` on an `Err` value: FromUtf8Error { bytes: [104, 105, 255], error: Utf8Error }"
            ),
            "called `Result::unwrap()` on an `Err` value: FromUtf8Error { bytes: [..], error: Utf8Error }"
        );
        assert_eq!(scrub_message("bytes: [1, 2"), "bytes: [..]");
        assert_eq!(
            scrub_message("plain `code` message"),
            "plain `code` message"
        );
        let report = format_report(
            &facts("byte index 1 is out of bounds of `password=hunter22`", ""),
            &Redactor::new(),
        );
        assert!(!report.contains("hunter22"), "{report}");
    }

    #[test]
    fn a_multi_line_environment_value_is_redacted_line_by_line() {
        let r = Redactor::new().env_value(
            "KEY",
            "-----BEGIN KEY-----\nabcdef123456\n-----END KEY-----",
        );
        assert_eq!(r.redact("found abcdef123456 here"), "found <env:KEY> here");
    }

    #[test]
    fn a_message_is_redacted_before_it_is_cut() {
        let home = "/home/alexsample";
        let message = format!("{}{home}/x", "m".repeat(MAX_MESSAGE_BYTES - 8));
        let report = format_report(&facts(&message, ""), &Redactor::new().home(Path::new(home)));
        assert!(!report.contains("/home/al"), "a cut path is still redacted");
    }

    #[test]
    fn a_stale_temporary_file_of_the_same_name_does_not_stop_a_write() {
        let tmp = scratch();
        let seq = FILE_SEQ.load(Ordering::Relaxed);
        let stale = tmp
            .path()
            .join(format!("{TEMP_PREFIX}{}-{seq}", std::process::id()));
        std::fs::write(&stale, "half").unwrap();
        // Another test may take this sequence number first; then this write uses the next one
        // and the stale file is simply left for pruning.
        let written = write_report(tmp.path(), "glintdiff", "whole", at(1)).unwrap();
        assert_eq!(std::fs::read_to_string(written).unwrap(), "whole");
    }
}
