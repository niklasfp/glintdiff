//! The assistant's answers prepared for display, while they are written and afterwards.
//!
//! An answer is Markdown a model wrote, so it is untrusted text: it goes through the rules of
//! [`crate::description`] (no HTML, an image is a link and never fetched, http(s) links only).
//! What is particular to an answer is that it grows a few characters at a time:
//!
//! - It is prepared in pieces. A piece that is complete, some top-level blocks that nothing
//!   written later can change, is prepared once and stays as it is; only the rest is prepared
//!   again as it grows, and a long rest only after it grew by a part of its length
//!   ([`TAIL_STEPS`]). So an answer costs in proportion to its length, and what a reader has
//!   above the end never changes under them. Where the pieces end follows from the text alone:
//!   an answer read from the review database has the pieces it had while it was written.
//! - Markdown that is not finished yet does not show as something it will not be
//!   ([`hold_back`]): `**` that is still open is closed for display, and what cannot be decided
//!   yet (half a link, the first row of a table, the word being written) waits. What is shown
//!   is never taken away again.
//!
//! A place an answer names (`src/a.rs:12`) becomes a link to it when the app asks for that
//! ([`Answers::refresh`]). Its destination is GlintDiff's own ([`place_of`]) and nothing the
//! text can write itself: the rules leave no destination but a web address. The text of the
//! link has the whole path, so a copy of it does; how much of that needs to show is in the
//! destination ([`folders_before_name`]).
//!
//! A frontend refreshes [`Answers`] when events were applied, never while it draws.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;

use pulldown_cmark::{Event, Parser, Tag, TagEnd};

use crate::description::{Description, MAX_DESCRIPTION_BYTES, apply_edits, description_options};
use crate::markdown::written_definitions;
use crate::references::LinkResolver;

use super::chat::{ChatEntry, Citation, citation_tokens};

/// The most of an answer that is formatted. What follows is shown as plain text.
pub const MAX_ANSWER_BYTES: usize = MAX_DESCRIPTION_BYTES;

/// A piece ends at the first block that starts this far into it.
const PIECE_BYTES: usize = 1024;

/// The rest of an answer up to this long is prepared again whenever it grew.
const SHORT_TAIL_BYTES: usize = 4 * 1024;

/// A longer rest (one long code block) is prepared again once it grew by this part of it.
const TAIL_STEPS: usize = 32;

/// How far back an unfinished link, image or tag may start and still be held back.
const MAX_HELD_LINK_BYTES: usize = 300;

/// The longest word held back until it is complete.
const MAX_HELD_WORD_BYTES: usize = 200;

/// How far back a single `*` or `_` may stand and still be held back. It is as often a
/// character of the text as the start of emphasis.
const MAX_HELD_EMPHASIS_BYTES: usize = 80;

/// How far a link, an image or a tag is followed to find where it ends, and how many runs of
/// emphasis are kept open: text made to be slow has no more of either.
const MAX_LINK_BYTES: usize = 512;
const MAX_OPENERS: usize = 32;

/// What the destination of a link to a place starts with; its path, its line and the length of
/// what does not have to show of the path follow.
const PLACE_PREFIX: &str = "#place:";

/// One piece of an answer, ready to draw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece<T> {
    /// Where the piece starts in the answer.
    start: usize,
    pub value: T,
}

/// The place the link `url` of an answer leads to; `None` for a link to a web address.
pub fn place_of(url: &str) -> Option<Citation> {
    Some(read_place(url)?.0)
}

/// How many bytes at the start of the text of the link `url` to a place are folders that do not
/// have to show: what is left names no other file of the review. 0 for any other link.
pub fn folders_before_name(url: &str) -> usize {
    read_place(url).map_or(0, |(_, folders)| folders)
}

fn read_place(url: &str) -> Option<(Citation, usize)> {
    let (rest, folders) = url.strip_prefix(PLACE_PREFIX)?.rsplit_once(':')?;
    let (path, line) = rest.rsplit_once(':')?;
    let place = Citation {
        path: path.to_string(),
        line: line.parse().ok()?,
    };
    Some((place, folders.parse().ok()?))
}

fn place_url(place: &Citation, folders: usize) -> String {
    format!("{PLACE_PREFIX}{}:{}:{folders}", place.path, place.line)
}

/// Where in `path` the name starts it goes by among the paths `known`: the name of the file,
/// with as many of the folders above it as tell it from every other path. `None` when it is
/// not among them.
pub fn name_start<'a>(path: &str, known: impl IntoIterator<Item = &'a str>) -> Option<usize> {
    let mut is_known = false;
    let mut parts = 1;
    for other in known {
        if other == path {
            is_known = true;
            continue;
        }
        let same = path.rsplit('/').zip(other.rsplit('/'));
        parts = parts.max(1 + same.take_while(|(a, b)| a == b).count());
    }
    let start = path.rmatch_indices('/').nth(parts - 1);
    is_known.then(|| start.map_or(0, |(slash, _)| slash + 1))
}

/// One answer, prepared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer<T> {
    /// As much of the answer as the pieces were made from.
    source: String,
    streaming: bool,
    /// Bytes of `source` in complete pieces.
    settled: usize,
    /// The complete pieces and, when `has_tail`, the rest.
    pieces: Vec<Piece<T>>,
    has_tail: bool,
    /// What the rest was shown as.
    tail: String,
}

impl<T> Default for Answer<T> {
    fn default() -> Self {
        Self {
            source: String::new(),
            streaming: true,
            settled: 0,
            pieces: Vec::new(),
            has_tail: false,
            tail: String::new(),
        }
    }
}

/// What preparing takes besides the text.
struct Setup<'a> {
    links: &'a LinkResolver,
    name_start: &'a dyn Fn(&str) -> Option<usize>,
    names: &'a Names,
}

/// Where the names of the paths start that an answer named so far. Looking for one reads every
/// path there is, and the end of an answer is prepared again each time it grows.
type Names = RefCell<HashMap<String, Option<usize>>>;

impl Setup<'_> {
    fn name_start(&self, path: &str) -> Option<usize> {
        if let Some(start) = self.names.borrow().get(path) {
            return *start;
        }
        let start = (self.name_start)(path);
        self.names.borrow_mut().insert(path.to_string(), start);
        start
    }
}

impl<T> Answer<T> {
    pub fn pieces(&self) -> &[Piece<T>] {
        &self.pieces
    }

    /// Follows the answer to `text`. Returns whether it did: a small addition to a long piece
    /// waits for more.
    fn update(
        &mut self,
        text: &str,
        streaming: bool,
        setup: &Setup<'_>,
        make: &mut dyn FnMut(Description) -> T,
    ) -> bool {
        if text.len() == self.source.len() && streaming == self.streaming && text == self.source {
            return false;
        }
        if !self.streaming || !text.starts_with(&self.source) {
            *self = Self::default();
        }
        let tail = text.len() - self.settled;
        if streaming && tail > SHORT_TAIL_BYTES {
            let grown = text.len() - self.source.len();
            if grown < tail / TAIL_STEPS {
                return false;
            }
        }
        self.source.push_str(&text[self.source.len()..]);
        self.streaming = streaming;

        let lines = match streaming {
            true => text[self.settled..].rfind('\n').map_or(0, |at| at + 1),
            false => text.len() - self.settled,
        };
        if self.settled < MAX_ANSWER_BYTES {
            for piece in complete_pieces(&text[self.settled..self.settled + lines]) {
                self.drop_tail();
                let end = self.settled + piece.len();
                self.push(&text[self.settled..end], setup, make);
                self.settled = end;
                if self.settled >= MAX_ANSWER_BYTES {
                    break;
                }
            }
        }
        let rest = &text[self.settled..];
        if self.settled >= MAX_ANSWER_BYTES {
            self.drop_tail();
            if !rest.trim().is_empty() {
                self.pieces.push(Piece {
                    start: self.settled,
                    value: make(Description::plain(
                        rest,
                        "The rest of this answer is too large to format.".to_string(),
                    )),
                });
                self.has_tail = true;
            }
            return true;
        }
        let shown = match streaming {
            true => hold_back(rest),
            false => Cow::Borrowed(rest),
        };
        if !self.has_tail || shown != self.tail {
            self.drop_tail();
            if !shown.trim().is_empty() {
                self.push(&shown, setup, make);
                self.has_tail = true;
                self.tail = shown.into_owned();
            }
        }
        if !streaming {
            self.resolve_definitions(setup, make);
        }
        true
    }

    fn drop_tail(&mut self) {
        if self.has_tail {
            self.pieces.pop();
            self.has_tail = false;
        }
        self.tail.clear();
    }

    fn push(&mut self, text: &str, setup: &Setup<'_>, make: &mut dyn FnMut(Description) -> T) {
        let piece = prepare_piece(self.settled, text, setup, make);
        self.pieces.push(piece);
    }

    /// A link can name a definition that stands in another piece, before or after it: once the
    /// answer is complete, the pieces that can hold such a link are prepared with the
    /// definitions.
    fn resolve_definitions(&mut self, setup: &Setup<'_>, make: &mut dyn FnMut(Description) -> T) {
        if self.pieces.len() < 2 || !self.source.contains("]:") {
            return;
        }
        let parser = Parser::new_ext(&self.source, description_options());
        let definitions = written_definitions(parser.reference_definitions());
        if definitions.is_empty() || definitions.len() > PIECE_BYTES * 4 {
            return;
        }
        let ends: Vec<usize> = self
            .pieces
            .iter()
            .skip(1)
            .map(|piece| piece.start)
            .chain([self.source.len()])
            .collect();
        for (piece, end) in self.pieces.iter_mut().zip(ends) {
            let text = &self.source[piece.start..end];
            if text.contains(']') {
                let text = format!("{text}\n\n{definitions}");
                *piece = prepare_piece(piece.start, &text, setup, make);
            }
        }
    }
}

fn prepare_piece<T>(
    start: usize,
    text: &str,
    setup: &Setup<'_>,
    make: &mut dyn FnMut(Description) -> T,
) -> Piece<T> {
    #[cfg(test)]
    PREPARED_BYTES.with(|bytes| bytes.set(bytes.get() + text.len()));
    let description = match Description::prepare_text(text, setup.links, "answer") {
        Description::Markdown(markdown) => Description::Markdown(link_places(markdown, setup)),
        other => other,
    };
    Piece {
        start,
        value: make(description),
    }
}

#[cfg(test)]
thread_local! {
    static PREPARED_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The answers of a conversation, prepared. `T` is what the frontend makes of a prepared piece.
#[derive(Clone, Debug)]
pub struct Answers<T> {
    links: LinkResolver,
    /// By the index of the transcript entry; `None` for an entry that is no answer.
    answers: Vec<Option<Answer<T>>>,
    names: Names,
}

impl<T> Default for Answers<T> {
    fn default() -> Self {
        Self {
            links: LinkResolver::default(),
            answers: Vec::new(),
            names: Names::default(),
        }
    }
}

impl<T> Answers<T> {
    /// Follows `entries`. Only what changed is prepared again, and everything when `links`
    /// did. A place whose path `name_start` knows ([`name_start`]) becomes a link; when what it
    /// knows changes, [`Self::forget`] comes first. Returns whether anything did change.
    pub fn refresh(
        &mut self,
        entries: &[ChatEntry],
        links: &LinkResolver,
        name_start: &dyn Fn(&str) -> Option<usize>,
        make: &mut dyn FnMut(Description) -> T,
    ) -> bool {
        let mut changed = self.answers.len() != entries.len();
        if *links != self.links {
            self.links = links.clone();
            self.answers.clear();
        }
        self.answers.resize_with(entries.len(), || None);
        let setup = Setup {
            links,
            name_start,
            names: &self.names,
        };
        for (entry, answer) in entries.iter().zip(&mut self.answers) {
            match entry {
                ChatEntry::Assistant { text, streaming } => {
                    changed |= answer
                        .get_or_insert_with(Answer::default)
                        .update(text, *streaming, &setup, make);
                }
                _ => changed |= answer.take().is_some(),
            }
        }
        changed
    }

    /// Forgets every answer: the next refresh prepares them again.
    pub fn forget(&mut self) {
        self.answers.clear();
        self.names.borrow_mut().clear();
    }

    /// The answer of the entry `index` of the transcript.
    pub fn get(&self, index: usize) -> Option<&Answer<T>> {
        self.answers.get(index)?.as_ref()
    }

    /// Everything the pieces were made into.
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.answers
            .iter_mut()
            .flatten()
            .flat_map(|answer| answer.pieces.iter_mut().map(|piece| &mut piece.value))
    }
}

/// The complete pieces at the start of `text`, which is whole lines. Its last block is in none
/// of them: it can still grow.
fn complete_pieces(text: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    if text.len() < PIECE_BYTES {
        return pieces;
    }
    let mut start = 0;
    let mut depth = 0_usize;
    for (event, range) in Parser::new_ext(text, description_options()).into_offset_iter() {
        let starts_block = depth == 0 && !matches!(event, Event::End(_));
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
        if !starts_block {
            continue;
        }
        // From the start of its line, so that an indented block keeps its indentation.
        let at = text[..range.start].rfind('\n').map_or(0, |at| at + 1);
        if at >= start + PIECE_BYTES {
            pieces.push(&text[start..at]);
            start = at;
        }
    }
    pieces
}

/// `text`, an answer that is still being written, without what cannot be shown yet, and with
/// what is open closed.
fn hold_back(text: &str) -> Cow<'_, str> {
    let line = text.rfind('\n').map_or(0, |at| at + 1);
    if let Some(fence) = open_fence(&text[..line]) {
        // The line can still become the end of the code.
        let last = text[line..].trim();
        let ends_code = !last.is_empty() && last.chars().all(|c| c == fence);
        return Cow::Borrowed(&text[..if ends_code { line } else { text.len() }]);
    }
    let mut end = hold_line(text, line);
    if end == text.len() {
        end = hold_word(text, line);
    }
    let (end, closers) = close_inline(text, end);
    // What was cut can leave nothing but a marker on the line.
    let line = text[..end].rfind('\n').map_or(0, |at| at + 1);
    let (end, closers) = match only_markers(&text[line..end]) {
        true => close_inline(text, line),
        false => (end, closers),
    };
    if closers.is_empty() {
        return Cow::Borrowed(&text[..end]);
    }
    Cow::Owned(format!("{}{closers}", text[..end].trim_end()))
}

/// The character of the code fence that is open at the end of `lines`.
fn open_fence(lines: &str) -> Option<char> {
    let mut open: Option<(char, usize)> = None;
    for line in lines.lines() {
        let line = match open {
            Some(_) => line.trim(),
            None => without_markers(line),
        };
        let Some(fence) = line.chars().next().filter(|c| matches!(c, '`' | '~')) else {
            continue;
        };
        let length = line.chars().take_while(|c| *c == fence).count();
        match open {
            Some((opened, at_least)) => {
                if fence == opened && length >= at_least && length == line.chars().count() {
                    open = None;
                }
            }
            None if length >= 3 && !line[length..].contains('`') => open = Some((fence, length)),
            None => {}
        }
    }
    open.map(|(fence, _)| fence)
}

/// `line` without the markers of the quotes and list items it is in.
fn without_markers(line: &str) -> &str {
    let mut line = line.trim_start();
    loop {
        let rest = match line.strip_prefix('>') {
            Some(rest) => rest,
            None => {
                let digits = line.bytes().take_while(u8::is_ascii_digit).count();
                let marker = match digits {
                    0 => line.strip_prefix(['-', '*', '+']),
                    1..=9 => line[digits..].strip_prefix(['.', ')']),
                    _ => None,
                };
                match marker {
                    Some(rest) if rest.is_empty() || rest.starts_with([' ', '\t']) => rest,
                    _ => return line,
                }
            }
        };
        line = rest.trim_start();
    }
}

/// Whether `line` has something on it, and nothing but what can become the start of a block.
fn only_markers(line: &str) -> bool {
    !line.trim().is_empty()
        && line.chars().all(|c| {
            c.is_whitespace()
                || c.is_ascii_digit()
                || matches!(
                    c,
                    '-' | '='
                        | '#'
                        | '*'
                        | '+'
                        | '>'
                        | '_'
                        | '~'
                        | '|'
                        | '`'
                        | '.'
                        | ')'
                        | '['
                        | ']'
                        | ':'
                        | '!'
                )
        })
}

fn is_row(line: &str) -> bool {
    line.trim_start().starts_with('|')
}

/// Where `text` ends when its last line, which starts at `line`, or the rows of a table before
/// it, have to wait as a whole.
fn hold_line(text: &str, line: usize) -> usize {
    let last = &text[line..];
    let start = without_markers(last);
    if only_markers(last) || start.starts_with("```") || start.starts_with("~~~") {
        return hold_row(text, line);
    }
    match last.is_empty() || is_row(last) {
        true => hold_row(text, line),
        false => text.len(),
    }
}

/// Where the text up to `line` ends without a row that is the only one of its table: it is a
/// table only when the next line says so.
fn hold_row(text: &str, line: usize) -> usize {
    let mut rows = text[..line]
        .split_inclusive('\n')
        .rev()
        .take_while(|line| is_row(line));
    match (rows.next(), rows.next()) {
        (Some(only), None) => line - only.len(),
        _ => line,
    }
}

/// Where `text` ends without the word that is being written on its last line.
fn hold_word(text: &str, line: usize) -> usize {
    let start = text[line..]
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_whitespace() || is_wide(*c))
        .map_or(line, |(at, c)| line + at + c.len_utf8());
    match text.len() - start <= MAX_HELD_WORD_BYTES {
        true => start,
        false => text.len(),
    }
}

/// A character of a script that is written without spaces between its words.
fn is_wide(c: char) -> bool {
    matches!(c, '\u{0e00}'..='\u{0eff}' | '\u{2e80}'..='\u{d7af}' | '\u{f900}'..='\u{faff}'
        | '\u{ff00}'..='\u{ffef}' | '\u{20000}'..='\u{3ffff}')
}

/// A run of `*`, `_` or `~` that opened emphasis.
struct Opener {
    at: usize,
    mark: char,
    count: usize,
}

/// Where `text[..end]` ends without a link, image, tag or emphasis that is not decided yet, and
/// what closes the emphasis and the code that is open there.
fn close_inline(text: &str, end: usize) -> (usize, String) {
    let start = paragraph_start(&text[..end]);
    let mut end = end;
    let mut openers: Vec<Opener> = Vec::new();
    let mut code: Option<usize> = None;
    let mut at = start;
    while at < end {
        let rest = &text[at..end];
        let Some(c) = rest.chars().next() else { break };
        let run = rest.chars().take_while(|next| *next == c).count();
        match c {
            '\\' => {
                at += 1 + rest[1..].chars().next().map_or(0, char::len_utf8);
            }
            '`' => match code_end(&rest[run..], run) {
                Some(length) => at += run + length,
                None if rest[run..].trim().is_empty() => end = at,
                None => {
                    code = Some(run);
                    break;
                }
            },
            '[' => match link_end(
                near(rest),
                end == text.len() && rest.len() <= MAX_LINK_BYTES,
            ) {
                Some(length) => at += length,
                None if end - at <= MAX_HELD_LINK_BYTES => {
                    end = at - usize::from(at > start && text[..at].ends_with('!'));
                }
                None => at += 1,
            },
            '<' if rest[1..]
                .starts_with(|c: char| c.is_ascii_alphabetic() || "/!?".contains(c)) =>
            {
                match near(rest).find('>') {
                    Some(length) => at += length + 1,
                    None if end - at <= MAX_HELD_LINK_BYTES => end = at,
                    None => at += 1,
                }
            }
            '*' | '_' | '~' => {
                let before = text[..at].chars().next_back();
                let after = rest[run..].chars().next();
                emphasis(&mut openers, at, c, run, before, after);
                at += run;
            }
            _ => at += c.len_utf8(),
        }
    }
    let mut closers = String::new();
    for opener in openers {
        let inner = opener.at + opener.count;
        if inner >= end || text[inner..end].trim().is_empty() {
            end = end.min(opener.at);
            code = None;
            break;
        }
        if opener.count == 1 && opener.mark != '~' {
            if end - opener.at <= MAX_HELD_EMPHASIS_BYTES {
                end = opener.at;
                code = None;
                break;
            }
            continue;
        }
        let mark = opener.mark.to_string().repeat(opener.count);
        closers.insert_str(0, &mark);
    }
    if let Some(run) = code {
        let gap = if text[..end].trim_end().ends_with('`') {
            " "
        } else {
            ""
        };
        closers.insert_str(0, &format!("{gap}{}", "`".repeat(run)));
    }
    (end, closers)
}

/// The start of `text`, as far as a link is followed.
fn near(text: &str) -> &str {
    let mut end = text.len().min(MAX_LINK_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Where the paragraph, heading, list item or quote at the end of `text` starts.
fn paragraph_start(text: &str) -> usize {
    let mut start = text.len();
    for line in text.split_inclusive('\n').rev() {
        if line.trim().is_empty() && start < text.len() {
            break;
        }
        start -= line.len();
        let inner = without_markers(line);
        if inner.len() < line.trim_start().len() || inner.starts_with(['#', '|']) {
            return start + (line.len() - inner.len());
        }
    }
    start
}

/// The length of inline code after its opening run of `run` backticks, its closing run with it.
fn code_end(text: &str, run: usize) -> Option<usize> {
    let mut at = 0;
    while let Some(next) = text[at..].find('`') {
        let start = at + next;
        let length = text[start..].bytes().take_while(|b| *b == b'`').count();
        at = start + length;
        if length == run {
            return Some(at);
        }
    }
    None
}

/// The length of the link, the reference or the bracketed text that `text` starts with. `None`
/// while it is not complete, which it is not when a destination can still follow (`at_end`).
fn link_end(text: &str, at_end: bool) -> Option<usize> {
    let label = matching(text, '[', ']')?;
    match text[label..].chars().next() {
        None if at_end => None,
        Some('(') => matching(&text[label..], '(', ')').map(|length| label + length),
        Some('[') => matching(&text[label..], '[', ']').map(|length| label + length),
        _ => Some(label),
    }
}

/// The length of `text`, which starts with `open`, up to and with the `close` that ends it.
fn matching(text: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0_usize;
    let mut escaped = false;
    for (at, c) in text.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some(at + close.len_utf8());
            }
        }
    }
    None
}

/// Notes a run of `count` `mark`s at `at`: it closes what is open, and opens what is left of it.
fn emphasis(
    openers: &mut Vec<Opener>,
    at: usize,
    mark: char,
    count: usize,
    before: Option<char>,
    after: Option<char>,
) {
    let is_space = |c: Option<char>| c.is_none_or(char::is_whitespace);
    let is_mark = |c: Option<char>| c.is_some_and(|c| !c.is_alphanumeric() && !c.is_whitespace());
    let left = !is_space(after) && (!is_mark(after) || is_space(before) || is_mark(before));
    let right = !is_space(before) && (!is_mark(before) || is_space(after) || is_mark(after));
    let (opens, closes) = match mark {
        '_' => (
            left && (!right || is_mark(before)),
            right && (!left || is_mark(after)),
        ),
        _ => (left, right),
    };
    let mut left_over = count;
    while closes && left_over > 0 {
        let Some(open) = openers.iter().rposition(|opener| opener.mark == mark) else {
            break;
        };
        let used = openers[open].count.min(left_over);
        left_over -= used;
        openers[open].count -= used;
        let keep = open + usize::from(openers[open].count > 0);
        openers.truncate(keep);
    }
    if opens && left_over > 0 && openers.len() < MAX_OPENERS {
        openers.push(Opener {
            at,
            mark,
            count: left_over,
        });
    }
}

/// Makes every place in the text and the inline code of `markdown` whose path is known a link
/// with its path and line. What is a link already stays what it is, and the text is left alone
/// when the result would hold any other link of this kind.
fn link_places(markdown: String, setup: &Setup<'_>) -> String {
    let link = |token: &str, place: &Citation| {
        let label = place_label(token, place)?;
        let folders = setup.name_start(&place.path)?;
        Some((label, place_url(place, folders)))
    };
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    let mut in_text = |run: Option<Range<usize>>| {
        let Some(run) = run else { return };
        for (token, place) in citation_tokens(&markdown[run.clone()]) {
            let token = run.start + token.start..run.start + token.end;
            if let Some((label, url)) = link(&markdown[token.clone()], &place) {
                edits.push((token, format!("[{}]({url})", label.replace('_', "\\_"))));
            }
        }
    };
    let mut codes: Vec<(Range<usize>, String)> = Vec::new();
    let mut no_links = 0_usize;
    // Text that adjoins is one run: a `_` in a path is an event of its own.
    let mut run: Option<Range<usize>> = None;
    for (event, range) in Parser::new_ext(&markdown, description_options()).into_offset_iter() {
        if matches!(event, Event::Text(_)) && no_links == 0 {
            match &mut run {
                Some(run) if run.end == range.start => run.end = range.end,
                _ => in_text(run.replace(range)),
            }
            continue;
        }
        in_text(run.take());
        match event {
            Event::Start(Tag::Link { .. } | Tag::Image { .. } | Tag::CodeBlock(_)) => no_links += 1,
            Event::End(TagEnd::Link | TagEnd::Image | TagEnd::CodeBlock) => no_links -= 1,
            Event::Code(code) if no_links == 0 => {
                if let Some((token, place)) = citation_tokens(&code).next()
                    && token == (0..code.len())
                    && let Some((label, url)) = link(&code, &place)
                {
                    codes.push((range, format!("[`{label}`]({url})")));
                }
            }
            _ => {}
        }
    }
    in_text(run);
    edits.extend(codes);
    let count = edits.len();
    if count == 0 {
        return markdown;
    }
    match apply_edits(&markdown, edits) {
        Some(linked) if place_links(&linked) == count => linked,
        _ => markdown,
    }
}

/// What the link to a place says: the path of its file and its lines. `None` when `token` says
/// more than that.
fn place_label(token: &str, citation: &Citation) -> Option<String> {
    let path = token.find([':', '#'])?;
    let lines = token[path + 1..].trim_start_matches('L');
    let digits = lines.bytes().take_while(u8::is_ascii_digit).count();
    let rest = &lines[digits..];
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let label = format!("{}:{}", citation.path, citation.line);
    if rest.is_empty() || rest.strip_prefix(':').is_some_and(is_number) {
        return Some(label);
    }
    let last = rest
        .strip_prefix(['-', '\u{2013}'])?
        .trim_start_matches('L');
    is_number(last).then(|| format!("{label}-{last}"))
}

/// How many links of `markdown` lead to a place.
fn place_links(markdown: &str) -> usize {
    Parser::new_ext(markdown, description_options())
        .filter(|event| {
            matches!(event, Event::Start(Tag::Link { dest_url, .. })
                if dest_url.starts_with(PLACE_PREFIX))
        })
        .count()
}

/// The answer the scenes of both apps draw: one of each kind of Markdown a model writes, about
/// the file at `path`.
#[doc(hidden)]
pub fn sample(path: &str) -> String {
    format!(
        "**Yes, with one gap.** The total can no longer wrap; it stops at `u64::MAX`, see \
         {path}:2.\n\n\
         ### What to look at\n\n\
         - `checked_mul` would *report* the overflow\n\
         - `saturating_mul` hides it from the caller\n\n\
         | Input | Before | Now |\n| --- | --- | --- |\n\
         | small | exact | exact |\n| too large | wraps | capped |\n\n\
         ```rust\nlet total = price.checked_mul(count)?;\n```\n\n\
         The caller should decide which of the two it wants."
    )
}

#[cfg(test)]
#[path = "answer/tests.rs"]
mod tests;
