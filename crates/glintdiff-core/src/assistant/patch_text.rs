//! The `*** Begin Patch` text some agents write a change as: a list of files to add, delete,
//! update or move, where the changed lines are found by the lines around them and not by a line
//! number.
//!
//! [`parse`] is strict and knows no wrapping around the text. [`Lines::change`] makes the changes
//! of one file. It can go by the lines exactly as they are written, or [`Fit::Loose`], as the
//! agents that made this format up find them: by what is left without the space around a line,
//! and with typographic quotes and dashes taken for plain ones. The text comes from a model, so
//! the search has a budget.

use std::cell::Cell;

/// What a patch says about one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FilePatch {
    pub path: String,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// The whole text of a new file.
    Add(String),
    Delete,
    Update {
        /// The file's new name.
        to: Option<String>,
        chunks: Vec<Chunk>,
    },
}

/// One change of a file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Chunk {
    pub old: Vec<String>,
    pub new: Vec<String>,
    /// A line above the change that is looked for first.
    pub below: Option<String>,
    /// The old lines are the last of the file.
    pub at_end: bool,
}

impl Chunk {
    fn is_empty(&self) -> bool {
        self.old.is_empty() && self.new.is_empty()
    }
}

/// Whether `text` is of this form at all, readable or not.
pub(super) fn is_patch_text(text: &str) -> bool {
    text.trim_start().starts_with("*** Begin Patch")
}

/// Reads a patch. `None` for a line it does not know, a change without lines, a patch of nothing,
/// and one that names a file twice, since what the second change starts from is not said.
pub(super) fn parse(text: &str) -> Option<Vec<FilePatch>> {
    let mut lines: Vec<&str> = text
        .trim()
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    if lines.pop()?.trim() != "*** End Patch" {
        return None;
    }
    let mut lines = lines.into_iter().peekable();
    if lines.next()?.trim() != "*** Begin Patch" {
        return None;
    }
    let mut files: Vec<FilePatch> = Vec::new();
    while let Some(header) = lines.next() {
        let header = header.trim_end();
        let (path, action) = if let Some(path) = header.strip_prefix("*** Add File: ") {
            let mut text = String::new();
            while let Some(line) = lines.next_if(|line| !is_file_header(line)) {
                text.push_str(line.strip_prefix('+')?);
                text.push('\n');
            }
            (path, Action::Add(text))
        } else if let Some(path) = header.strip_prefix("*** Delete File: ") {
            (path, Action::Delete)
        } else {
            let path = header.strip_prefix("*** Update File: ")?;
            let to = match lines.next_if(|line| line.starts_with("*** Move to:")) {
                Some(line) => Some(name(&line["*** Move to:".len()..])?),
                None => None,
            };
            let mut chunks: Vec<Chunk> = Vec::new();
            while let Some(line) = lines.next_if(|line| !is_file_header(line)) {
                read_change(line, &mut chunks)?;
            }
            if chunks.last().is_none_or(Chunk::is_empty) {
                return None;
            }
            (path, Action::Update { to, chunks })
        };
        files.push(FilePatch {
            path: name(path)?,
            action,
        });
    }
    let mut names = std::collections::HashSet::new();
    let once = files.iter().all(|file| {
        let to = match &file.action {
            Action::Update { to, .. } => to.as_ref(),
            _ => None,
        };
        names.insert(&file.path) && to.is_none_or(|to| names.insert(to))
    });
    (once && !files.is_empty()).then_some(files)
}

fn name(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Whether `line` starts the next file. A space before it makes it a line of the file above.
fn is_file_header(line: &str) -> bool {
    ["*** Add File: ", "*** Delete File: ", "*** Update File: "]
        .iter()
        .any(|header| line.starts_with(header))
}

/// Reads one line below the header of a file that is updated.
fn read_change(line: &str, chunks: &mut Vec<Chunk>) -> Option<()> {
    let marker = line.trim_end();
    if marker == "@@" || marker.starts_with("@@ ") {
        if chunks.last().is_some_and(Chunk::is_empty) {
            return None;
        }
        chunks.push(Chunk {
            below: marker
                .strip_prefix("@@ ")
                .filter(|below| !below.is_empty())
                .map(str::to_string),
            ..Chunk::default()
        });
        return Some(());
    }
    if marker == "*** End of File" {
        let last = chunks.last_mut().filter(|chunk| !chunk.is_empty())?;
        last.at_end = true;
        return Some(());
    }
    if chunks.is_empty() {
        chunks.push(Chunk::default());
    }
    let chunk = chunks.last_mut()?;
    if chunk.at_end {
        // Nothing comes after the end of a file but the space before the next header.
        return marker.is_empty().then_some(());
    }
    if let Some(added) = line.strip_prefix('+') {
        chunk.new.push(added.to_string());
    } else if let Some(removed) = line.strip_prefix('-') {
        chunk.old.push(removed.to_string());
    } else {
        // An empty line of the file can have lost the space before it.
        let kept = match line {
            "" => "",
            line => line.strip_prefix(' ')?,
        };
        chunk.old.push(kept.to_string());
        chunk.new.push(kept.to_string());
    }
    Some(())
}

/// How the lines of a change are looked for in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fit {
    /// As they are written, and in one place only.
    Exact,
    /// As the agents do it: the first place, exact before less exact.
    Loose,
}

/// Why a change has no place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Misfit {
    Absent,
    /// The lines are there more than once.
    Many,
    /// It only adds lines and does not say where.
    Unplaced,
    /// The search took too long.
    GaveUp,
}

/// The text of a file with the changes of a patch made. What the search may still cost is in
/// `budget`, about one for each byte it looks at.
///
/// As the agents write it, the result ends with a line break.
pub(super) fn apply(
    text: &str,
    chunks: &[Chunk],
    fit: Fit,
    budget: &Cell<usize>,
) -> Result<String, Misfit> {
    let (mark, body) = match text.strip_prefix('\u{feff}') {
        Some(body) => ("\u{feff}", body),
        None => ("", text),
    };
    let mut lines: Vec<&str> = body.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    let mut places: Vec<(usize, usize, &[String])> = Vec::new();
    let mut from = 0;
    for chunk in chunks {
        if let Some(below) = &chunk.below {
            let below = std::slice::from_ref(below);
            from = find(&lines, below, from, false, fit, budget)? + 1;
        }
        let (mut old, mut new) = (chunk.old.as_slice(), chunk.new.as_slice());
        if old.is_empty() {
            if fit == Fit::Exact {
                return Err(Misfit::Unplaced);
            }
            places.push((lines.len(), 0, new));
            continue;
        }
        let mut found = find(&lines, old, from, chunk.at_end, fit, budget);
        // An empty last line can stand for the file's last line break.
        if found == Err(Misfit::Absent) && old.last().is_some_and(String::is_empty) {
            old = &old[..old.len() - 1];
            if new.last().is_some_and(String::is_empty) {
                new = &new[..new.len() - 1];
            }
            found = find(&lines, old, from, chunk.at_end, fit, budget);
        }
        let at = found?;
        places.push((at, old.len(), new));
        from = at + old.len();
    }
    places.sort_by_key(|place| place.0);
    let mut result: Vec<&str> = Vec::new();
    let mut kept = 0;
    for (at, removed, new) in places {
        result.extend(&lines[kept..at]);
        result.extend(new.iter().map(String::as_str));
        kept = at + removed;
    }
    result.extend(&lines[kept..]);
    if result.last() != Some(&"") {
        result.push("");
    }
    Ok(format!("{mark}{}", result.join("\n")))
}

fn find(
    lines: &[&str],
    wanted: &[String],
    from: usize,
    at_end: bool,
    fit: Fit,
    budget: &Cell<usize>,
) -> Result<usize, Misfit> {
    if wanted.is_empty() || wanted.len() > lines.len() {
        return Err(Misfit::Absent);
    }
    let last = lines.len() - wanted.len();
    let from = if at_end { from.max(last) } else { from };
    let same: &[fn(&str, &str) -> bool] = &[
        |one, two| one == two,
        |one, two| one.trim_end() == two.trim_end(),
        |one, two| one.trim() == two.trim(),
        |one, two| {
            one.trim()
                .chars()
                .map(plain)
                .eq(two.trim().chars().map(plain))
        },
    ];
    let same = match fit {
        Fit::Exact => &same[..1],
        Fit::Loose => same,
    };
    for (step, same) in same.iter().enumerate() {
        let fits = |at: usize| -> Result<bool, Misfit> {
            for (line, wanted) in lines[at..].iter().zip(wanted) {
                let looked_at = match step {
                    0 if line.len() != wanted.len() => 0,
                    _ => line.len() + wanted.len(),
                };
                let left = budget.get().checked_sub(1 + looked_at);
                budget.set(left.unwrap_or(0));
                left.ok_or(Misfit::GaveUp)?;
                if !same(line, wanted) {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        let mut found = None;
        for at in from..=last {
            if !fits(at)? {
                continue;
            }
            if fit == Fit::Loose {
                return Ok(at);
            }
            if found.replace(at).is_some() {
                return Err(Misfit::Many);
            }
        }
        if let Some(at) = found {
            return Ok(at);
        }
    }
    Err(Misfit::Absent)
}

/// A typographic quote, dash or space as the plain one.
fn plain(ch: char) -> char {
    match ch {
        '\u{2018}'..='\u{201b}' => '\'',
        '\u{201c}'..='\u{201f}' => '"',
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        '\u{a0}' | '\u{2002}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => ' ',
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn patch(body: &str) -> Option<Vec<FilePatch>> {
        parse(&format!("*** Begin Patch\n{body}\n*** End Patch"))
    }

    fn update(text: &str, body: &str, fit: Fit) -> Result<String, Misfit> {
        let files = patch(&format!("*** Update File: a\n{body}")).expect("a patch");
        let Action::Update { chunks, .. } = &files[0].action else {
            unreachable!("an update");
        };
        apply(text, chunks, fit, &Cell::new(1_000_000))
    }

    #[test]
    fn a_patch_is_read_file_by_file() {
        let files = patch(
            "*** Add File: new.txt\n+one\n+\n*** Delete File: gone.txt\n*** Update File: a.txt\n\
             *** Move to: b.txt\n@@ fn main\n-old\n+new\n kept\n\n@@\n-x\n*** End of File",
        )
        .expect("a patch");
        let lines = |lines: &[&str]| lines.iter().map(|line| line.to_string()).collect();
        assert_eq!(
            files,
            [
                FilePatch {
                    path: "new.txt".into(),
                    action: Action::Add("one\n\n".into())
                },
                FilePatch {
                    path: "gone.txt".into(),
                    action: Action::Delete
                },
                FilePatch {
                    path: "a.txt".into(),
                    action: Action::Update {
                        to: Some("b.txt".into()),
                        chunks: vec![
                            Chunk {
                                old: lines(&["old", "kept", ""]),
                                new: lines(&["new", "kept", ""]),
                                below: Some("fn main".into()),
                                at_end: false,
                            },
                            Chunk {
                                old: lines(&["x"]),
                                at_end: true,
                                ..Chunk::default()
                            },
                        ],
                    }
                },
            ]
        );
    }

    #[test]
    fn what_it_does_not_know_is_no_patch() {
        for body in [
            "",
            "hello",
            "*** Update File: a",
            "*** Update File: a\n@@\n@@\n-x",
            "*** Update File: a\n@@ -1 +1 @@",
            "*** Update File: a\nx",
            "*** Update File: a\n*** Move to:\n-x",
            "*** Update File: a\n*** End of File",
            "*** Update File: a\n-x\n*** End of File\n-y",
            "*** Update File: \n-x",
            "*** Add File: a\nno plus",
            "*** Delete File: a\n-x",
            // What the second change starts from is not said.
            "*** Update File: a\n-x\n*** Update File: a\n-y",
            "*** Update File: a\n*** Move to: b\n-x\n*** Add File: b\n+y",
        ] {
            assert_eq!(patch(body), None, "{body}");
        }
        assert_eq!(parse("*** Begin Patch"), None);
        assert_eq!(parse("*** Begin Patch\n*** Delete File: a"), None);
        assert_eq!(parse("*** Delete File: a\n*** End Patch"), None);
    }

    #[test]
    fn lines_are_found_as_they_are_or_as_the_agents_find_them() {
        let text = "fn a\n  x\nfn b\n  x\nend\n";
        // The first place in one way, no place in the other.
        assert_eq!(
            update(text, "@@\n-  x\n+  y", Fit::Exact),
            Err(Misfit::Many)
        );
        assert_eq!(
            update(text, "@@\n-  x\n+  y", Fit::Loose).unwrap(),
            "fn a\n  y\nfn b\n  x\nend\n"
        );
        for fit in [Fit::Exact, Fit::Loose] {
            assert_eq!(
                update(text, "@@ fn b\n-  x\n+  y", fit).unwrap(),
                "fn a\n  x\nfn b\n  y\nend\n"
            );
            assert_eq!(update(text, "@@\n-no", fit), Err(Misfit::Absent));
            assert_eq!(update(text, "@@ fn c\n-end", fit), Err(Misfit::Absent));
            // The changes come in the order of the file.
            assert_eq!(
                update(text, "@@\n-end\n@@\n-fn a", fit),
                Err(Misfit::Absent)
            );
            assert_eq!(
                update("\u{feff}a\nb", "@@\n-a\n+c", fit).unwrap(),
                "\u{feff}c\nb\n"
            );
        }
        assert_eq!(update(text, "@@\n-x\n+y", Fit::Exact), Err(Misfit::Absent));
        assert_eq!(
            update(
                "say \u{201c}hi\u{201d} \n",
                "@@\n-say \"hi\"\n+bye",
                Fit::Loose
            )
            .unwrap(),
            "bye\n"
        );
        assert_eq!(update(text, "+z", Fit::Exact), Err(Misfit::Unplaced));
        assert_eq!(
            update(text, "+z", Fit::Loose).unwrap(),
            format!("{text}z\n")
        );
        let ends = "x\ny\nx\n";
        assert_eq!(
            update(ends, "@@\n-x\n+z\n*** End of File", Fit::Exact).unwrap(),
            "x\ny\nz\n"
        );
    }

    #[test]
    fn a_search_made_to_take_long_is_given_up() {
        let text = "\n".repeat(400_000);
        let lines = "-\n".repeat(200_000);
        let files = patch(&format!("*** Update File: a\n@@\n{lines}-x")).expect("a patch");
        let Action::Update { chunks, .. } = &files[0].action else {
            unreachable!("an update");
        };
        let budget = Cell::new(1_000_000);
        // The second search is one for the same card, after the first used the budget up.
        for fit in [Fit::Loose, Fit::Exact] {
            assert_eq!(apply(&text, chunks, fit, &budget), Err(Misfit::GaveUp));
            assert_eq!(budget.get(), 0);
        }
    }

    /// Only the end of a line is not looked at: with a space before it a header is a line of
    /// the file.
    #[test]
    fn a_context_line_that_reads_like_a_header_is_a_line_of_the_file() {
        for header in ["Add File", "Delete File", "Update File"] {
            let files = patch(&format!(
                "*** Update File: src/b.txt\n one\n *** {header}: src/a.txt\n-two\n+TWO"
            ))
            .unwrap();
            assert_eq!(files.len(), 1, "{header}");
            assert_eq!(files[0].path, "src/b.txt");
            let Action::Update { chunks, .. } = &files[0].action else {
                panic!("{files:?}");
            };
            assert_eq!(chunks[0].old[1], format!("*** {header}: src/a.txt"));
        }
        // Space after it changes nothing.
        let files = patch("*** Update File: b.txt\n-two\n+TWO\n*** Delete File: a.txt  ").unwrap();
        assert_eq!(files.len(), 2);
    }
}
