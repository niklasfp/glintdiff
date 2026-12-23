use super::*;
use crate::autolinks::Autolink;

/// What the tests make of a piece: the prepared Markdown as it is.
type Shown = Answers<Description>;

fn known(path: &str) -> Option<usize> {
    name_start(
        path,
        ["src/session.rs", "src/http/my_client.rs", "Cargo.toml"],
    )
}

fn entry(text: &str, streaming: bool) -> ChatEntry {
    ChatEntry::Assistant {
        text: text.to_string(),
        streaming,
    }
}

fn refresh(answers: &mut Shown, text: &str, streaming: bool) {
    answers.refresh(
        &[entry(text, streaming)],
        &LinkResolver::default(),
        &known,
        &mut |description| description,
    );
}

fn whole(text: &str) -> Shown {
    let mut answers = Shown::default();
    refresh(&mut answers, text, false);
    answers
}

fn markdown(description: &Description) -> &str {
    match description {
        Description::Markdown(markdown) => markdown,
        Description::Plain { text, .. } => text,
        Description::Empty => "",
    }
}

/// The Markdown of the only answer, its pieces joined.
fn joined(answers: &Shown) -> String {
    let answer = answers.get(0).expect("an answer");
    let pieces: Vec<&str> = answer.pieces().iter().map(|p| markdown(&p.value)).collect();
    pieces.join("\n")
}

/// What a reader sees of the answer, without its spaces.
fn visible(answers: &Shown) -> String {
    let mut out = String::new();
    for piece in answers.get(0).expect("an answer").pieces() {
        for event in Parser::new_ext(markdown(&piece.value), description_options()) {
            if let Event::Text(text) | Event::Code(text) = event {
                out.extend(text.chars().filter(|c| !c.is_whitespace()));
            }
        }
    }
    out
}

const SAMPLE: &str = "\
## What changes

The retry in `src/session.rs:61` now **waits for the lock**, see [the notes](https://example.com/a_b) \
and src/http/my_client.rs:12-18. It costs 2 * 3 calls, *not* six.

1. First the **session** is read
   with a second line.
2. Then `close()` runs.

   ```rust
   fn main() { let a = \"**\"; }
   ```
3. ~~Nothing~~ else.

| File | Lines |
| --- | ---: |
| `a.rs` | 12 |
| b | **3** |

- [x] done
- [ ] open
  - nested __twice__

> [!NOTE]
> Quoted text goes on
> here.

```
| not | a table |
```

Last words, with <b>tags</b> and ![a picture](https://example.com/p.png) in them.
";

#[test]
fn an_answer_follows_the_rules_of_a_comment() {
    let shown = joined(&whole(
        "**Bold** <script>x</script> ![shot](https://example.com/a.png) [local](file:///etc/passwd) \
         [web](https://example.com)",
    ));
    assert!(shown.contains("**Bold**"), "{shown}");
    assert!(!shown.contains("<script>"), "{shown}");
    assert!(!shown.contains("!["), "{shown}");
    assert!(!shown.contains("file:"), "{shown}");
    assert!(shown.contains("[web](https://example.com)"), "{shown}");
}

#[test]
fn what_was_shown_is_never_taken_away_while_an_answer_is_written() {
    let long = format!("{SAMPLE}\n{SAMPLE}\n{SAMPLE}");
    for text in [SAMPLE, &long] {
        let mut answers = Shown::default();
        let mut before = String::new();
        for (end, _) in text.char_indices().skip(1) {
            refresh(&mut answers, &text[..end], true);
            let now = visible(&answers);
            assert!(
                now.starts_with(&before),
                "after {:?}\n was {before:?}\n now {now:?}",
                &text[end.saturating_sub(60)..end]
            );
            before = now;
        }
        refresh(&mut answers, text, false);
        let now = visible(&answers);
        assert!(now.starts_with(&before), "was {before:?}\n now {now:?}");
    }
}

#[test]
fn an_answer_ends_as_it_is_read_whole_however_it_arrived() {
    let text = format!("{SAMPLE}\n{SAMPLE}\n1. a\n\n2. b\n\n{SAMPLE}\n{SAMPLE}\n{SAMPLE}");
    let expected = whole(&text);
    assert!(expected.get(0).unwrap().pieces().len() > 2);
    for step in [1, 7, 61, 997] {
        let mut answers = Shown::default();
        let mut at = 0;
        while at < text.len() {
            at = (at + step).min(text.len());
            refresh(&mut answers, &text[..at], true);
        }
        refresh(&mut answers, &text, false);
        assert_eq!(answers.get(0), expected.get(0), "in steps of {step}");
    }
}

#[test]
fn a_complete_piece_is_not_made_again() {
    let text = format!("{SAMPLE}\n{SAMPLE}\n{SAMPLE}");
    let mut answers = Answers::<usize>::default();
    let mut made = 0;
    let mut first = None;
    for (end, _) in text.char_indices().skip(1) {
        answers.refresh(
            &[entry(&text[..end], true)],
            &LinkResolver::default(),
            &known,
            &mut |_| {
                made += 1;
                made
            },
        );
        let pieces = answers.get(0).unwrap().pieces();
        if pieces.len() > 1 {
            let first = *first.get_or_insert(pieces[0].value);
            assert_eq!(pieces[0].value, first);
        }
    }
    assert!(first.is_some());
}

#[test]
fn a_long_answer_costs_in_proportion_to_its_length() {
    let prepared = |text: &str| {
        PREPARED_BYTES.with(|bytes| bytes.set(0));
        let mut answers = Shown::default();
        let mut at = 0;
        while at < text.len() {
            at = (at + 16).min(text.len());
            refresh(&mut answers, &text[..at], true);
        }
        refresh(&mut answers, text, false);
        PREPARED_BYTES.with(std::cell::Cell::get) / text.len()
    };
    let code = |lines: usize| format!("```\n{}```\n", "let answer = 42;\n".repeat(lines));
    let prose = |times: usize| format!("{SAMPLE}\n").repeat(times);
    for make in [&code as &dyn Fn(usize) -> String, &|n| prose(n / 60)] {
        let (short, long) = (prepared(&make(1_000)), prepared(&make(8_000)));
        assert!(
            long <= short * 2 + 40,
            "{short} and then {long} times its length"
        );
    }
}

#[test]
fn unfinished_markdown_waits_or_is_closed() {
    for (text, expected) in [
        // Open emphasis and code are closed; the word being written waits.
        ("It **waits for th", "It **waits for**"),
        ("It **wai", "It"),
        ("run `cargo test --loc", "run `cargo test`"),
        ("~~old text goes", "~~old text~~"),
        ("a **b *c d e", "a **b**"),
        // Links, images and tags wait whole.
        ("see [the notes](https://exa", "see"),
        ("see [the no", "see"),
        ("see ![a picture](https://exa", "see"),
        ("a <span class=\"x", "a"),
        // A line of nothing but markers can become anything.
        ("text\n\n-", "text"),
        ("text\n--", "text"),
        ("text\n\n- **", "text"),
        ("text\n\n12.", "text"),
        ("text\n\n```ru", "text"),
        // A row of a table waits until it is known that there is one, and then until it is whole.
        ("text\n\n| a | b |\n", "text"),
        ("text\n\n| a | b |\n| --", "text"),
        ("| a | b |\n| - | - |\n| c", "| a | b |\n| - | - |"),
        // Code stays as it is, but for a fence that may be about to close.
        ("```rust\nlet a = **b", "```rust\nlet a = **b"),
        ("```rust\nlet a;\n``", "```rust\nlet a;"),
        // What is no markup is shown.
        ("2 * 3 is ", "2 * 3 is"),
        ("a < b and ", "a < b and"),
        ("snake_case_name is ", "snake_case_name is"),
        // A script without spaces has no words to wait for.
        ("変更は安全", "変更は安全"),
    ] {
        assert_eq!(hold_back(text).trim_end(), expected, "{text:?}");
    }
}

#[test]
fn a_place_becomes_a_link_that_only_glintdiff_can_make() {
    let shown = joined(&whole(
        "See `src/session.rs:61`, src/http/my_client.rs:12-18, src/other.rs:3, \
         [mine](#place:Cargo.toml:1) and [src/session.rs:9](https://example.com).",
    ));
    let first = "#place:src/session.rs:61:4";
    let second = "#place:src/http/my_client.rs:12:9";
    assert!(
        shown.contains(&format!("[`src/session.rs:61`]({first})")),
        "{shown}"
    );
    assert!(
        shown.contains(&format!(r"[src/http/my\_client.rs:12-18]({second})")),
        "{shown}"
    );
    assert!(shown.contains("src/other.rs:3"), "{shown}");
    assert_eq!(shown.matches("#place:").count(), 2, "{shown}");
    let place = |path: &str, line| {
        Some(Citation {
            path: path.to_string(),
            line,
        })
    };
    assert_eq!(place_of(first), place("src/session.rs", 61));
    assert_eq!(place_of(second), place("src/http/my_client.rs", 12));
    assert_eq!(place_of("https://example.com"), None);
    // The text of the link has the path; what shows starts at the name of the file.
    assert_eq!(folders_before_name(first), "src/".len());
    assert_eq!(folders_before_name(second), "src/http/".len());
    assert_eq!(folders_before_name("https://example.com:80:4"), 0);
}

#[test]
fn a_path_goes_by_as_much_of_it_as_no_other_path_has() {
    let known = [
        "src/lib.rs",
        "crates/a/src/lib.rs",
        "crates/b/src/lib.rs",
        "lib.rs",
        "crates/b/src/main.rs",
        "crates/b/src/domain.rs",
    ];
    let name = |path: &'static str| name_start(path, known).map(|start| &path[start..]);
    assert_eq!(name("crates/a/src/lib.rs"), Some("a/src/lib.rs"));
    assert_eq!(name("crates/b/src/lib.rs"), Some("b/src/lib.rs"));
    // Nothing of the path is left out where the rest of it ends another one.
    assert_eq!(name("src/lib.rs"), Some("src/lib.rs"));
    assert_eq!(name("lib.rs"), Some("lib.rs"));
    assert_eq!(name("crates/b/src/main.rs"), Some("main.rs"));
    assert_eq!(name("crates/c/src/lib.rs"), None);
}

#[test]
fn every_path_is_looked_for_once_until_the_answers_are_forgotten() {
    let looked = std::cell::Cell::new(0);
    let count = |path: &str| {
        looked.set(looked.get() + 1);
        known(path)
    };
    let mut answers = Shown::default();
    let mut refresh = |text: &str| {
        answers.refresh(
            &[entry(text, true)],
            &LinkResolver::default(),
            &count,
            &mut |d| d,
        );
        if text.is_empty() {
            answers.forget();
        }
    };
    refresh("See src/session.rs:1 and src/other.rs:2 here.\n");
    refresh("See src/session.rs:1 and src/other.rs:2 here.\nAnd src/session.rs:4 there.\n");
    assert_eq!(looked.get(), 2);
    refresh("");
    refresh("See src/session.rs:1 here.\n");
    assert_eq!(looked.get(), 3);
}

#[test]
fn a_place_in_a_code_block_stays_code() {
    let shown = joined(&whole("```\nsrc/session.rs:61\n```\n"));
    assert!(!shown.contains("#place:"), "{shown}");
}

#[test]
fn a_link_finds_its_definition_in_another_piece() {
    let text =
        format!("See [the notes][n].\n\n{SAMPLE}\n{SAMPLE}\n[n]: https://example.com/notes\n");
    let answers = whole(&text);
    assert!(answers.get(0).unwrap().pieces().len() > 1);
    let first = markdown(&answers.get(0).unwrap().pieces()[0].value);
    let leads = Parser::new_ext(first, description_options()).any(|event| {
        matches!(event, Event::Start(Tag::Link { dest_url, .. }) if &*dest_url == "https://example.com/notes")
    });
    assert!(leads, "{first}");
}

#[test]
fn an_answer_that_is_too_long_goes_on_as_plain_text() {
    let text = format!("{SAMPLE}\n").repeat(MAX_ANSWER_BYTES / SAMPLE.len() + 20);
    let answers = whole(&text);
    let pieces = answers.get(0).unwrap().pieces();
    assert!(matches!(pieces[0].value, Description::Markdown(_)));
    let Some(Description::Plain { note, .. }) = pieces.last().map(|p| &p.value) else {
        panic!("the end is not plain");
    };
    assert!(note.starts_with("The rest of this answer"), "{note}");
}

#[test]
fn references_are_linked_and_linked_again_when_the_patterns_change() {
    let entries = [entry("Fixes PROJ-12.", false)];
    let mut answers = Shown::default();
    let mut refresh = |links: &LinkResolver| {
        answers.refresh(&entries, links, &known, &mut |d| d);
        joined(&answers)
    };
    assert!(!refresh(&LinkResolver::default()).contains("]("));
    let pattern = Autolink {
        key_prefix: "PROJ-".to_string(),
        url_template: "https://tracker.example.com/<num>".to_string(),
        is_alphanumeric: false,
    };
    let links = LinkResolver::new(vec![pattern], None);
    assert!(refresh(&links).contains("https://tracker.example.com/12"));
}

#[test]
fn a_discarded_or_cleared_answer_leaves_nothing_behind() {
    let mut answers = Shown::default();
    refresh(&mut answers, "First words ", true);
    refresh(&mut answers, "Other ", true);
    assert_eq!(joined(&answers).trim(), "Other");
    answers.refresh(&[], &LinkResolver::default(), &known, &mut |d| d);
    assert!(answers.get(0).is_none());
}

/// Pieces of Markdown put together in every order, a few characters at a time: nothing panics,
/// and the answer ends as it is read whole.
#[test]
fn any_text_can_arrive_in_any_steps() {
    const PARTS: &[&str] = &[
        "**",
        "*",
        "_",
        "`",
        "```\n",
        "~~",
        "[",
        "](",
        ")",
        "]",
        "!",
        "<a",
        ">",
        "> ",
        "- ",
        "1. ",
        "| a ",
        "|\n",
        "| - |\n",
        "\n",
        "\n\n",
        "word ",
        "\u{00e6}\u{00f8} ",
        "\u{65e5}\u{672c}",
        "# ",
        "\\",
        "src/session.rs:6",
        "https://example.com/a",
        "---\n",
        "<!--",
        "[n]: https://example.com\n",
        "    ",
        "\t",
        "\u{1f600}",
    ];
    let mut seed = 0x9e37_79b9_u64;
    let mut next = |below: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as usize % below
    };
    for _ in 0..60 {
        let text: String = (0..500).map(|_| PARTS[next(PARTS.len())]).collect();
        let mut answers = Shown::default();
        let mut at = 0;
        while at < text.len() {
            at += 1 + next(40);
            while at < text.len() && !text.is_char_boundary(at) {
                at += 1;
            }
            refresh(&mut answers, &text[..at.min(text.len())], true);
        }
        refresh(&mut answers, &text, false);
        assert_eq!(answers.get(0), whole(&text).get(0), "{text:?}");
    }
}

#[test]
fn text_made_to_be_slow_is_held_back_quickly() {
    for unit in [
        "[", "[a](", "<a", "*a ", "*a a~ ", "`` ` ", "_a", "![", "\\[", "> ", "| a\n", "- ",
    ] {
        let time = |bytes: usize| {
            let text = unit.repeat(bytes / unit.len());
            let started = std::time::Instant::now();
            let _ = hold_back(&text);
            started.elapsed()
        };
        // Four times the text may take eight times as long. The two are read next to each other
        // and one good round is enough, so a busy machine does not condemn the text.
        let rounds: Vec<_> = (0..5)
            .map(|_| (time(64 * 1024), time(256 * 1024)))
            .collect();
        assert!(
            rounds
                .iter()
                .any(|(small, large)| *large < *small * 8 + std::time::Duration::from_millis(50)),
            "{unit:?} took {rounds:?}"
        );
    }
}
