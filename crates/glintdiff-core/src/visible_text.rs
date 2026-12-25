//! Text somebody else wrote, made safe to show: characters that cannot be seen, or that change
//! the reading direction, can make one text pass for another. This is the one place that says
//! which characters those are.

/// `text` from an agent, a host or a file, made safe to draw: a control character, one that
/// changes the reading direction and one that cannot be seen is written as its code
/// (`<U+202E>`), so it is neither obeyed nor missed. A tab becomes spaces, and a line break stays.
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

/// [`visible_text`] with its line breaks written out too, for what is shown as one line: a
/// title, a path, an address.
pub fn one_line(text: &str) -> String {
    visible_text(text).replace('\n', "<U+000A>")
}

/// How a tab is shown.
pub(crate) const TAB: &str = "    ";

pub(crate) fn push_visible(out: &mut String, ch: char) {
    if ch == '\t' {
        out.push_str(TAB);
    } else if ch.is_control() || is_hidden(ch) {
        out.push_str(&format!("<U+{:04X}>", ch as u32));
    } else {
        out.push(ch);
    }
}

/// Characters that take no room, or look like a space or nothing and are none to a shell or a
/// file name, and can hide text or a difference. The emoji variation selector
/// (`U+FE0F`) is ordinary text.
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

/// Whether `ch` can make a text read as something it is not: it changes the reading direction,
/// or takes no room, or looks like nothing.
pub(crate) fn is_hidden(ch: char) -> bool {
    is_bidi_control(ch) || is_unseen(ch)
}

/// Whether a title somebody wrote is shown without `ch`: it changes the reading direction, or is
/// a joiner, a word joiner or a soft hyphen, which never show. What picks the form of the
/// character before it (a variation selector, the tags of a flag) stays: names and flags are
/// written with them. Not for what is approved or followed: that asks [`is_hidden`].
pub(crate) fn is_left_out_of_titles(ch: char) -> bool {
    is_bidi_control(ch)
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200D}'
                | '\u{2060}'..='\u{2064}'
                | '\u{FEFF}'
        )
}

/// Unicode bidirectional override, embedding and isolate characters that could reorder
/// untrusted text in a single-line summary.
pub(crate) fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}
