//! Emoji shortcodes in Markdown: `:rocket:` is shown as the emoji it names.
//!
//! The table is small and fixed: the names GitHub uses for the emoji that turn up in pull
//! requests and README files. A name that is not in it stays as it is written, colons and
//! all, and so does one that stands where it could be part of something else: inside a word,
//! a web address or a time (`10:30:45`), in code, in the destination of a link.
//!
//! A shortcode is replaced in the Markdown source, before anything else reads it
//! ([`replace_shortcodes`]), so every reader of the text sees the same emoji in the same
//! place. Only text is touched, and only where the replacement leaves the Markdown around it
//! reading as it did: a shortcode has whitespace, or the start or end of its line, on both
//! sides, where the marks of emphasis, a link's `[` `]` and a table's `|` may stand in
//! between and a full stop or a comma may follow. The text of a link that is also its label
//! (`[:rocket:]`, `[:rocket:][]`) is left alone, because the label would no longer be the
//! one that is defined.
//!
//! That the Markdown reads as it did is not left to those rules: the text with its
//! replacements is read once more and compared with the text as written. Unless the two are
//! the same Markdown but for what their text says (the same blocks, the same links to the
//! same destinations, the same code and HTML), nothing is replaced. Text that was checked
//! before the replacement, a pull request description that may only link to web addresses,
//! is therefore still what it was checked to be.

use std::borrow::Cow;
use std::ops::Range;

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};

/// Longest name in [`SHORTCODES`]; a longer run between two colons is not looked up.
const MAX_NAME_BYTES: usize = 32;

/// The shortcodes that are replaced, by name, in byte order of the names.
const SHORTCODES: &[(&str, &str)] = &[
    ("+1", "👍"),
    ("-1", "👎"),
    ("alarm_clock", "⏰"),
    ("ambulance", "🚑"),
    ("arrow_down", "⬇️"),
    ("arrow_left", "⬅️"),
    ("arrow_right", "➡️"),
    ("arrow_up", "⬆️"),
    ("art", "🎨"),
    ("bar_chart", "📊"),
    ("beers", "🍻"),
    ("bell", "🔔"),
    ("black_circle", "⚫"),
    ("blue_heart", "💙"),
    ("bookmark", "🔖"),
    ("bookmark_tabs", "📑"),
    ("books", "📚"),
    ("boom", "💥"),
    ("broken_heart", "💔"),
    ("bug", "🐛"),
    ("bulb", "💡"),
    ("calendar", "📅"),
    ("chart_with_upwards_trend", "📈"),
    ("checkered_flag", "🏁"),
    ("clap", "👏"),
    ("clipboard", "📋"),
    ("closed_lock_with_key", "🔐"),
    ("coffee", "☕"),
    ("computer", "💻"),
    ("confused", "😕"),
    ("construction", "🚧"),
    ("crossed_fingers", "🤞"),
    ("cry", "😢"),
    ("exclamation", "❗"),
    ("eyes", "👀"),
    ("facepalm", "🤦"),
    ("fire", "🔥"),
    ("gear", "⚙️"),
    ("gift", "🎁"),
    ("globe_with_meridians", "🌐"),
    ("green_circle", "🟢"),
    ("green_heart", "💚"),
    ("grin", "😁"),
    ("hammer", "🔨"),
    ("hammer_and_wrench", "🛠️"),
    ("heart", "❤️"),
    ("heart_eyes", "😍"),
    ("heavy_check_mark", "✔️"),
    ("heavy_minus_sign", "➖"),
    ("heavy_plus_sign", "➕"),
    ("hourglass", "⌛"),
    ("hourglass_flowing_sand", "⏳"),
    ("information_source", "ℹ️"),
    ("joy", "😂"),
    ("key", "🔑"),
    ("label", "🏷️"),
    ("large_blue_circle", "🔵"),
    ("laughing", "😆"),
    ("link", "🔗"),
    ("lipstick", "💄"),
    ("lock", "🔒"),
    ("loud_sound", "🔊"),
    ("loudspeaker", "📢"),
    ("mag", "🔍"),
    ("mega", "📣"),
    ("memo", "📝"),
    ("muscle", "💪"),
    ("mute", "🔇"),
    ("new", "🆕"),
    ("no_entry", "⛔"),
    ("no_entry_sign", "🚫"),
    ("ok_hand", "👌"),
    ("orange_circle", "🟠"),
    ("package", "📦"),
    ("page_facing_up", "📄"),
    ("pencil2", "✏️"),
    ("point_down", "👇"),
    ("point_left", "👈"),
    ("point_right", "👉"),
    ("pray", "🙏"),
    ("purple_circle", "🟣"),
    ("pushpin", "📌"),
    ("question", "❓"),
    ("rage", "😡"),
    ("raised_hands", "🙌"),
    ("recycle", "♻️"),
    ("red_circle", "🔴"),
    ("rewind", "⏪"),
    ("robot", "🤖"),
    ("rocket", "🚀"),
    ("rotating_light", "🚨"),
    ("scream", "😱"),
    ("see_no_evil", "🙈"),
    ("seedling", "🌱"),
    ("shield", "🛡️"),
    ("shrug", "🤷"),
    ("smile", "😄"),
    ("smiley", "😃"),
    ("sob", "😭"),
    ("sparkles", "✨"),
    ("speech_balloon", "💬"),
    ("star", "⭐"),
    ("stop_sign", "🛑"),
    ("sunglasses", "😎"),
    ("sweat_smile", "😅"),
    ("tada", "🎉"),
    ("test_tube", "🧪"),
    ("thinking", "🤔"),
    ("thumbsdown", "👎"),
    ("thumbsup", "👍"),
    ("triangular_flag_on_post", "🚩"),
    ("truck", "🚚"),
    ("unlock", "🔓"),
    ("warning", "⚠️"),
    ("wastebasket", "🗑️"),
    ("wave", "👋"),
    ("white_check_mark", "✅"),
    ("white_circle", "⚪"),
    ("wink", "😉"),
    ("wrench", "🔧"),
    ("x", "❌"),
    ("yellow_circle", "🟡"),
    ("zap", "⚡"),
];

/// The emoji `name` stands for, when it is one of [`SHORTCODES`].
fn emoji(name: &str) -> Option<&'static str> {
    SHORTCODES
        .binary_search_by(|(known, _)| (*known).cmp(name))
        .ok()
        .map(|index| SHORTCODES[index].1)
}

/// A known shortcode whose opening colon is at `open` in `text`: where it ends, after its
/// closing colon, and its emoji.
fn shortcode_at(text: &str, open: usize) -> Option<(usize, &'static str)> {
    let bytes = text.as_bytes();
    let name_start = open + 1;
    let name_len = bytes[name_start..]
        .iter()
        .take(MAX_NAME_BYTES + 1)
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
        .count();
    let close = name_start + name_len;
    if name_len == 0 || name_len > MAX_NAME_BYTES || bytes.get(close) != Some(&b':') {
        return None;
    }
    emoji(&text[name_start..close]).map(|emoji| (close + 1, emoji))
}

/// Whether a known shortcode is written anywhere in `source`, wherever it stands.
fn names_a_shortcode(source: &str) -> bool {
    source
        .match_indices(':')
        .any(|(open, _)| shortcode_at(source, open).is_some())
}

/// Whether what stands before the opening colon at `open` leaves the shortcode on its own.
/// `text_start` is where the run of text it is part of starts.
fn stands_alone_before(source: &str, open: usize, text_start: usize) -> bool {
    let before = &source[..open];
    let on_its_own = |before: &str| before.chars().next_back().is_none_or(char::is_whitespace);
    if open > text_start {
        return on_its_own(before);
    }
    // At the start of its text, markup may stand before it: the marks that open emphasis,
    // or the `[` of a link, or the `|` of a table cell.
    let unmarked = before.trim_end_matches(['*', '_', '~']);
    let unmarked = if unmarked.len() == before.len() {
        before.strip_suffix(['[', '|']).unwrap_or(before)
    } else {
        unmarked
    };
    on_its_own(unmarked)
}

/// Whether what stands after the closing colon, at `end`, leaves the shortcode on its own.
/// `text_end` is where the run of text it is part of ends.
fn stands_alone_after(source: &str, end: usize, text_end: usize) -> bool {
    let after = &source[end..];
    let on_its_own = |after: &str| after.chars().next().is_none_or(char::is_whitespace);
    if end < text_end {
        // Punctuation that ends a sentence or a bracket may follow directly.
        return on_its_own(after.trim_start_matches(['.', ',', ';', '!', '?', ')']))
            || on_its_own(after);
    }
    let unmarked = after.trim_start_matches(['*', '_', '~']);
    let unmarked = if unmarked.len() == after.len() {
        after.strip_prefix([']', '|']).unwrap_or(after)
    } else {
        unmarked
    };
    on_its_own(unmarked)
}

/// The shortcodes to replace in the text at `text` of `source`, added to `found`.
fn find_in_text(source: &str, text: Range<usize>, found: &mut Vec<(Range<usize>, &'static str)>) {
    let mut at = text.start;
    while let Some(open) = source[at..text.end].find(':').map(|i| at + i) {
        at = open + 1;
        let Some((end, emoji)) = shortcode_at(&source[..text.end], open) else {
            continue;
        };
        if stands_alone_before(source, open, text.start)
            && stands_alone_after(source, end, text.end)
        {
            found.push((open..end, emoji));
            at = end;
        }
    }
}

/// Whether the text of a link of this type is the label its destination is defined under.
pub(crate) const fn text_is_label(link_type: LinkType) -> bool {
    matches!(
        link_type,
        LinkType::Collapsed
            | LinkType::CollapsedUnknown
            | LinkType::Shortcut
            | LinkType::ShortcutUnknown
    )
}

/// The events of `source` without what its text says: a run of text is `None`, whatever it
/// holds, and everything else is the event itself.
fn markup(source: &str, options: Options) -> impl Iterator<Item = Option<Event<'_>>> {
    let mut in_text = false;
    Parser::new_ext(source, options).filter_map(move |event| {
        let was_text = std::mem::replace(&mut in_text, matches!(event, Event::Text(_)));
        match event {
            Event::Text(_) if was_text => None,
            Event::Text(_) => Some(None),
            other => Some(Some(other)),
        }
    })
}

/// Whether two texts are the same Markdown but for what their text says: the same blocks and
/// marks in the same order, the same links and images with the same destinations, the same
/// code and the same HTML.
pub(crate) fn same_markup<'a>(a: &'a str, b: &'a str, options: Options) -> bool {
    markup(a, options).eq(markup(b, options))
}

/// `source` with its emoji shortcodes replaced, read with the extensions `options`. Text
/// without a known shortcode is handed back as it is, without being parsed.
///
/// Lines stay lines: a replacement never adds or removes a line break. And the Markdown stays
/// the Markdown it was: when the text with its replacements would read as anything else than
/// the text as written does (another link, a link less), `source` is handed back unchanged.
pub(crate) fn replace_shortcodes(source: &str, options: Options) -> Cow<'_, str> {
    if !names_a_shortcode(source) {
        return Cow::Borrowed(source);
    }
    let mut found: Vec<(Range<usize>, &'static str)> = Vec::new();
    let mut in_code_block = false;
    // The links and images open around the text being looked at: whether the text of each
    // is its label.
    let mut labels: Vec<bool> = Vec::new();
    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(_)) => in_code_block = true,
            Event::End(TagEnd::CodeBlock) => in_code_block = false,
            Event::Start(Tag::Link { link_type, .. } | Tag::Image { link_type, .. }) => {
                labels.push(text_is_label(link_type));
            }
            Event::End(TagEnd::Link | TagEnd::Image) => {
                labels.pop();
            }
            // Text that is not the source as written (an entity, an escape) is left alone.
            Event::Text(text)
                if !in_code_block
                    && !labels.contains(&true)
                    && source.get(range.clone()) == Some(&*text) =>
            {
                find_in_text(source, range, &mut found);
            }
            _ => {}
        }
    }
    if found.is_empty() {
        return Cow::Borrowed(source);
    }
    found.sort_by_key(|(range, _)| range.start);
    let mut out = String::with_capacity(source.len());
    let mut at = 0;
    for (range, emoji) in found {
        // Text does not overlap, but nothing here depends on the parser keeping to that.
        if range.start < at {
            continue;
        }
        out.push_str(&source[at..range.start]);
        out.push_str(emoji);
        at = range.end;
    }
    out.push_str(&source[at..]);
    if same_markup(source, &out, options) {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replaced(source: &str) -> String {
        let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
        replace_shortcodes(source, options).into_owned()
    }

    #[test]
    fn the_table_is_in_the_order_it_is_searched_in() {
        for pair in SHORTCODES.windows(2) {
            assert!(pair[0].0 < pair[1].0, "{} before {}", pair[0].0, pair[1].0);
        }
        for (name, emoji) in SHORTCODES {
            assert!(name.len() <= MAX_NAME_BYTES, "{name}");
            assert_eq!(super::emoji(name), Some(*emoji), "{name}");
            assert!(!emoji.is_ascii(), "{name}");
        }
    }

    #[test]
    fn a_known_shortcode_on_its_own_is_its_emoji() {
        for (source, expected) in [
            (":rocket:", "🚀"),
            (":rocket: Shipped", "🚀 Shipped"),
            ("Shipped :rocket:", "Shipped 🚀"),
            ("Done :tada:, thanks :+1:.", "Done 🎉, thanks 👍."),
            ("(works :white_check_mark:)", "(works ✅)"),
            ("# :memo: Notes", "# 📝 Notes"),
            (
                "- :x: failed\n- :white_check_mark: passed",
                "- ❌ failed\n- ✅ passed",
            ),
            ("**:warning: Careful**", "**⚠️ Careful**"),
            ("**Careful :warning:**", "**Careful ⚠️**"),
            ("_:bulb:_ and ~~:bug:~~", "_💡_ and ~~🐛~~"),
            (
                "[:books: Docs](https://example.com)",
                "[📚 Docs](https://example.com)",
            ),
            (
                "| a | b |\n|---|---|\n| :x: |:rocket:|",
                "| a | b |\n|---|---|\n| ❌ |🚀|",
            ),
            ("> :bulb: a quote", "> 💡 a quote"),
            ("one\n:rocket:\nthree", "one\n🚀\nthree"),
        ] {
            assert_eq!(replaced(source), expected, "{source:?}");
        }
    }

    #[test]
    fn an_unknown_or_partial_name_stays_as_written() {
        for source in [
            ":no_such_emoji:",
            ":rocket",
            "rocket:",
            ":rock et:",
            "::",
            ": :",
            ":Rocket:",
            ":rocket_:",
            ":rockets:",
            "a::b",
            "std::fmt::Display",
            "at 10:30:45 today",
            "ratio 1:x:2",
            "key:x:value",
        ] {
            assert_eq!(replaced(source), source, "{source:?}");
        }
    }

    #[test]
    fn a_shortcode_inside_something_else_stays_as_written() {
        for source in [
            // In a word, a path or an address.
            "a:rocket:",
            ":rocket:b",
            "a:rocket:b",
            "https://example.com/:rocket:/x",
            "https://example.com/a :rocket:b",
            "see(:rocket:)",
            // In code.
            "`:rocket:`",
            "``a :rocket: b``",
            "```\n:rocket:\n```",
            "    :rocket: in an indented block",
            // In a destination or a title, and where a backslash takes the colon's meaning.
            "[docs](https://example.com/ ':rocket:')",
            "[docs]: https://example.com/:rocket:",
            "\\:rocket:",
            // In HTML.
            "<span title=\":rocket:\">x</span>",
            "<div>\n:rocket:\n</div>",
            // Beside marks of emphasis that do not stand on their own.
            "a**:rocket:**",
            "**:rocket:**b",
            "(**:rocket:**)",
        ] {
            assert_eq!(replaced(source), source, "{source:?}");
        }
        // Next to one that is replaced, the other still is not.
        assert_eq!(replaced("`:x:` :x:"), "`:x:` ❌");
        assert_eq!(replaced(":x::x: :x:"), ":x::x: ❌");
    }

    /// The destinations of the links and images of `source`, in reading order.
    fn destinations(source: &str) -> Vec<String> {
        let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
        Parser::new_ext(source, options)
            .filter_map(|event| match event {
                Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) => {
                    Some(dest_url.into_string())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_text_of_a_link_that_is_its_label_stays_as_written() {
        let defined = "\n\n[:rocket:]: https://example.com/launch\n";
        for link in ["[:rocket:]", "[:rocket:][]", "![:rocket:]", "![:rocket:][]"] {
            let source = format!("See {link} and :tada: now{defined}");
            let shown = replaced(&source);
            assert_eq!(shown, source.replace(":tada:", "🎉"), "{source:?}");
            assert_eq!(destinations(&shown), ["https://example.com/launch"]);
        }
        // A label written apart from the text is not text, and the text is.
        assert_eq!(
            replaced("[:rocket: Launch][:rocket:]\n\n[:rocket:]: https://example.com\n"),
            "[🚀 Launch][:rocket:]\n\n[:rocket:]: https://example.com\n"
        );
    }

    #[test]
    fn a_replacement_never_changes_what_links_where() {
        // Brackets that are text as written and a definition under the emoji they would
        // hold: replaced, each of these would be a link the text as written does not have.
        for source in [
            "See [:rocket:] now\n\n[🚀]: file:///etc/passwd\n",
            "See [the :rocket: report] now\n\n[the 🚀 report]: file:///etc/passwd\n",
            "See [:rocket:][] now\n\n[🚀]: javascript:alert(1)\n",
            "![:rocket:]\n\n[🚀]: https://tracker.example/p.png\n",
            "[a \\] :rocket: b]\n\n[a \\] 🚀 b]: file:///etc/passwd\n",
            "| a |\n|---|\n| [:x:] |\n\n[❌]: file:///etc/passwd\n",
            // Defined both ways: the label picks the definition, so the text stays.
            "[:rocket:]\n\n[:rocket:]: https://example.com\n\n[🚀]: file:///etc/passwd\n",
        ] {
            let shown = replaced(source);
            assert_eq!(destinations(&shown), destinations(source), "{source:?}");
            assert_eq!(shown, source);
        }
        // Nothing is replaced in a text where one replacement would change a link, and
        // everything is where none does.
        assert_eq!(
            replaced(":tada: [:rocket:]\n\n[🚀]: file:///etc/passwd\n"),
            ":tada: [:rocket:]\n\n[🚀]: file:///etc/passwd\n"
        );
        assert_eq!(
            replaced(":tada: [:rocket:]\n\n[other]: file:///etc/passwd\n"),
            "🎉 [🚀]\n\n[other]: file:///etc/passwd\n"
        );
    }

    #[test]
    fn replaced_text_is_the_same_markdown_whatever_stands_around_a_shortcode() {
        // Every pair of what may stand before and after a shortcode, with definitions that
        // would catch a label made by replacing it.
        let around = [
            "",
            " ",
            "a",
            "[",
            "]",
            "![",
            "](x)",
            "[]",
            "*",
            "**",
            "_",
            "~~",
            "`",
            "|",
            "<",
            ">",
            "\\",
            "(",
            ")",
            "!",
            "&amp;",
            "\n",
            "\n\n",
            "- ",
            "> ",
            "# ",
            "[🚀]",
            "[🚀]: /x",
        ];
        let defs = "\n\n[🚀]: file:///a\n[x 🚀]: file:///b\n[🚀 x]: file:///c\n[:rocket:]: /d\n";
        let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
        for before in around {
            for after in around {
                for word in ["", "x "] {
                    let source = format!("{before}{word}:rocket:{after}{defs}");
                    let shown = replaced(&source);
                    assert!(same_markup(&source, &shown, options), "{source:?}");
                    assert_eq!(destinations(&shown), destinations(&source), "{source:?}");
                }
            }
        }
    }

    #[test]
    fn replacing_keeps_every_line_where_it_was() {
        let source = "# :memo: Title\n\n:rocket: one\n\n> [!NOTE]\n> :bulb: two\n\n- :x:\n";
        let shown = replaced(source);
        assert_ne!(shown, source);
        assert_eq!(shown.lines().count(), source.lines().count());
        for (before, after) in source.lines().zip(shown.lines()) {
            assert_eq!(before.is_empty(), after.is_empty());
        }
        // Nothing is left to replace, so a second reading changes nothing.
        assert_eq!(replaced(&shown), shown);
    }

    #[test]
    fn text_written_to_be_slow_is_read_in_time_proportional_to_its_size() {
        let size = 256 * 1024;
        let fill = |unit: &str| unit.repeat(size / unit.len());
        for source in [
            fill(":"),
            fill(":x"),
            fill(":x:"),
            fill(":x: "),
            fill("a:x:"),
            fill("*:x:*"),
            fill("**:x: "),
            fill(":aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            format!("{}:x:", fill("*")),
            format!(":x:{}", fill("*")),
            format!("{} :x:", fill("[")),
            fill(":x:\n"),
        ] {
            let started = std::time::Instant::now();
            let shown = replaced(&source);
            assert!(
                started.elapsed() < std::time::Duration::from_secs(5),
                "{} bytes starting {:?} took {:?}",
                source.len(),
                &source[..12],
                started.elapsed()
            );
            assert!(shown.len() <= source.len() * 2);
        }
    }
}
