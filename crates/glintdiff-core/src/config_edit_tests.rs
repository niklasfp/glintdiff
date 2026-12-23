use super::*;

fn table(text: &str) -> Table {
    toml::from_str(text).expect("test TOML")
}

fn keys(dotted: &str) -> Vec<Step> {
    dotted
        .split('.')
        .map(|key| Step::Key(key.to_string()))
        .collect()
}

fn put(text: &str, at: &str, value: impl Into<Value>) -> String {
    let edit = Edit::Set {
        path: keys(at),
        value: value.into(),
    };
    apply(text, &[edit]).expect("the key can be set")
}

fn take(text: &str, at: &str) -> String {
    apply(text, &[Edit::Remove { path: keys(at) }]).expect("the key can be removed")
}

fn strings(values: &[&str]) -> Vec<Value> {
    values.iter().map(|v| Value::from(*v)).collect()
}

fn change_list(text: &str, at: &str, before: Vec<Value>, after: Vec<Value>) -> String {
    let edit = Edit::List {
        path: keys(at),
        before,
        after,
    };
    apply(text, &[edit]).expect("the list can be changed")
}

fn view(name: &str, query: &str) -> Value {
    let mut view = Table::new();
    view.insert("name".into(), name.into());
    view.insert("query".into(), query.into());
    Value::Table(view)
}

#[test]
fn a_value_is_replaced_and_every_other_byte_stays() {
    let text = "\u{feff}# mine\r\n\r\n  [ui]   # look\r\n\ttheme   =  'dark'\t# at night\r\n\
                later = { a = 1 , b=[ 1,2 , ] }\r\n\r\n\r\n[unknown.\"a b\"]\r\nx = 0x1F";
    assert_eq!(
        put(text, "ui.theme", "light"),
        text.replace("'dark'", "\"light\"")
    );
}

#[test]
fn a_new_key_goes_behind_the_last_one_of_its_section() {
    assert_eq!(
        put(
            "[ui]\n  theme = \"dark\"\n\n# below\n[diff]\n",
            "ui.mouse",
            false
        ),
        "[ui]\n  theme = \"dark\"\n  mouse = false\n\n# below\n[diff]\n"
    );
    assert_eq!(
        put("[ui]\r\n# nothing yet\r\n", "ui.mouse", false),
        "[ui]\r\nmouse = false\r\n# nothing yet\r\n"
    );
    // A text without a line ending at its end keeps none.
    assert_eq!(put("[ui]\na = 1", "ui.b", 2), "[ui]\na = 1\nb = 2");
    assert_eq!(put("[ui]", "ui.b", 2), "[ui]\nb = 2");
}

#[test]
fn a_new_section_goes_next_to_its_relatives() {
    assert_eq!(put("", "ui.theme", "light"), "[ui]\ntheme = \"light\"\n");
    assert_eq!(
        put("\u{feff}", "ui.theme", "light"),
        "\u{feff}[ui]\ntheme = \"light\"\n"
    );
    assert_eq!(
        put("# only this\n", "ui.theme", "light"),
        "# only this\n\n[ui]\ntheme = \"light\"\n"
    );
    assert_eq!(
        put(
            "[ui]\na = 1\n\n# the diff\n[diff]\nb = 1\n",
            "ui.fonts.code.size",
            14
        ),
        "[ui]\na = 1\n\n[ui.fonts.code]\nsize = 14\n\n# the diff\n[diff]\nb = 1\n"
    );
    assert_eq!(
        put("[diff.preview]\nsvg = true\n", "diff.lines", 5),
        "[diff]\nlines = 5\n\n[diff.preview]\nsvg = true\n"
    );
    assert_eq!(
        put("[ui]\na = 1", "diff.lines", 5),
        "[ui]\na = 1\n\n[diff]\nlines = 5"
    );
}

#[test]
fn a_table_goes_on_the_way_it_is_written() {
    assert_eq!(
        put("ui.theme = \"dark\"\nother = 1\n", "ui.mouse", true),
        "ui.theme = \"dark\"\nui.mouse = true\nother = 1\n"
    );
    assert_eq!(
        put("[ui]\nfonts.code.size = 12\n", "ui.fonts.code.weight", 700),
        "[ui]\nfonts.code.size = 12\nfonts.code.weight = 700\n"
    );
    assert_eq!(
        put(
            "[ui]\nfonts = { code = { size = 12 } } # f\n",
            "ui.fonts.code.weight",
            700
        ),
        "[ui]\nfonts = { code = { size = 12, weight = 700 } } # f\n"
    );
    assert_eq!(
        put("[ui]\nfonts = {}\n", "ui.fonts.code.weight", 700),
        "[ui]\nfonts = { code = { weight = 700 } }\n"
    );
    assert_eq!(
        put(
            "ui = { fonts.code.size = 1 }\n",
            "ui.fonts.code.weight",
            700
        ),
        "ui = { fonts.code.size = 1, fonts.code.weight = 700 }\n"
    );
    assert_eq!(
        put("[ui]\na = 1\n", "ui.\u{e6} b", "x"),
        "[ui]\na = 1\n\"\u{e6} b\" = \"x\"\n"
    );
}

#[test]
fn a_removed_key_leaves_its_comments() {
    assert_eq!(
        take(
            "[ui]\n# above\ntheme = \"dark\" # behind\nb = 1\n",
            "ui.theme"
        ),
        "[ui]\n# above\n# behind\nb = 1\n"
    );
    assert_eq!(take("[ui]\na = 1\r\nb = 2\r\n", "ui.a"), "[ui]\nb = 2\r\n");
    assert_eq!(take("[ui]\na = 1\nb = 2", "ui.b"), "[ui]\na = 1");
    assert_eq!(take("[ui]\na = 1 # why", "ui.a"), "[ui]\n# why");
    assert_eq!(
        take(
            "[a]\nlist = [\n  1, # one\n  # two\n  2,\n]\nb = 1\n",
            "a.list"
        ),
        "[a]\n# one\n# two\nb = 1\n"
    );
    assert_eq!(
        take("[ui]\nf = { a = 1, b = 2, c = 3 }\n", "ui.f.a"),
        "[ui]\nf = { b = 2, c = 3 }\n"
    );
    assert_eq!(
        take("[ui]\nf = { a = 1, b = 2, c = 3 }\n", "ui.f.c"),
        "[ui]\nf = { a = 1, b = 2 }\n"
    );
    // A hash in a text is no comment.
    assert_eq!(take("[ui]\na = \"# x\"\nb = 1\n", "ui.a"), "[ui]\nb = 1\n");
}

#[test]
fn a_removed_table_takes_its_sections_with_it() {
    let text = "[s.one]\na = 1\n\n# about one\n[s.one.env]\nK = \"v\" # secret place\n\n\
                # about two\n[s.two]\na = 2\n";
    assert_eq!(
        take(text, "s.one"),
        "# about one\n# secret place\n\n# about two\n[s.two]\na = 2\n"
    );
    assert_eq!(take("[a]\nx = 1\n\n[b]\ny = 1\n", "b"), "[a]\nx = 1\n");
    assert_eq!(take("[a]\nx = 1\n\n[b]\ny = 1", "b"), "[a]\nx = 1");
    assert_eq!(take("[b]\ny = 1\n", "b"), "");
}

#[test]
fn a_list_of_sections_is_changed_by_its_entries() {
    let text = "[q]\non = true\n\n# mine\n[[q.v]]\nname = \"A\"\nquery = \"a\" # why\n\n\
                [[q.v]]\nname = \"B\"\nquery = \"b\"\nextra = 1\n\n[z]\n";
    let before = || vec![view("A", "a"), view("B", "b")];
    let mut b = view("B", "b");
    b.as_table_mut().unwrap().insert("extra".into(), 1.into());
    let known = || vec![view("A", "a"), b.clone()];

    // Renamed in place.
    assert_eq!(
        change_list(text, "q.v", known(), vec![view("A2", "a"), b.clone()]),
        text.replace("\"A\"", "\"A2\"")
    );
    // Moved with what belongs to it.
    assert_eq!(
        change_list(text, "q.v", known(), vec![b.clone(), view("A", "a")]),
        "[q]\non = true\n\n[[q.v]]\nname = \"B\"\nquery = \"b\"\nextra = 1\n\n# mine\n\
         [[q.v]]\nname = \"A\"\nquery = \"a\" # why\n\n[z]\n"
    );
    // One more, and a key this version does not know stays.
    let mut after = before();
    after.push(view("C", "c"));
    assert_eq!(
        change_list(text, "q.v", before(), after),
        text.replace(
            "extra = 1\n",
            "extra = 1\n\n[[q.v]]\nname = \"C\"\nquery = \"c\"\n"
        )
    );
    // The last one removed takes the list away and not its comments.
    assert_eq!(
        change_list(text, "q.v", known(), Vec::new()),
        "[q]\non = true\n\n# mine\n# why\n\n[z]\n"
    );
    assert_eq!(
        change_list("[q]\non = true\n", "q.v", Vec::new(), before()),
        "[q]\non = true\n\n[[q.v]]\nname = \"A\"\nquery = \"a\"\n\n[[q.v]]\nname = \"B\"\n\
         query = \"b\"\n"
    );
}

#[test]
fn an_inline_list_keeps_its_layout_and_its_comments() {
    let text = "a = [\n  \"x\", # first\n  # about y\n  \"y\",\n  \"z\"\n]\n";
    let known = || strings(&["x", "y", "z"]);
    assert_eq!(
        change_list(text, "a", known(), strings(&["x", "y", "z", "w"])),
        "a = [\n  \"x\", # first\n  # about y\n  \"y\",\n  \"z\",\n  \"w\"\n]\n"
    );
    assert_eq!(
        change_list(text, "a", known(), strings(&["y", "z"])),
        "a = [\n  # first\n  # about y\n  \"y\",\n  \"z\"\n]\n"
    );
    assert_eq!(
        change_list(text, "a", known(), strings(&["y", "x", "z"])),
        "a = [\n  # about y\n  \"y\",\n  \"x\", # first\n  \"z\"\n]\n"
    );
    assert_eq!(
        change_list(
            "a = [1, 2, 3]\n",
            "a",
            vec![1.into(), 2.into(), 3.into()],
            vec![3.into(), 1.into()]
        ),
        "a = [3, 1]\n"
    );
    assert_eq!(
        change_list("a = [ ]\n", "a", Vec::new(), strings(&["x"])),
        "a = [\"x\"]\n"
    );
    assert_eq!(
        change_list(
            "v = [{ name = \"A\", query = \"a\", more = 1 }]\n",
            "v",
            vec![view("A", "a")],
            vec![view("A", "b"), view("C", "c")]
        ),
        "v = [{ name = \"A\", query = \"b\", more = 1 }, { name = \"C\", query = \"c\" }]\n"
    );
}

#[test]
fn entries_of_somebody_else_stay() {
    let text = "[[v]]\nname = \"A\"\nquery = \"a\"\n\n[[v]]\nname = \"Theirs\"\nquery = \"t\"\n\n\
                [[v]]\nname = \"B\"\nquery = \"theirs\"\n";
    let out = change_list(
        text,
        "v",
        vec![view("A", "a"), view("B", "b"), view("Gone", "g")],
        vec![view("B", "b"), view("A", "mine"), view("Gone", "g")],
    );
    assert_eq!(
        table(&out)["v"],
        Value::Array(vec![
            view("B", "theirs"),
            view("A", "mine"),
            view("Theirs", "t")
        ])
    );
}

#[test]
fn a_whole_table_is_written_again_when_it_is_gone() {
    let server = |command: &str| {
        table(&format!(
            "transport = \"stdio\"\ncommand = \"{command}\"\nenv = {{ K = \"v\" }}"
        ))
    };
    let edit = Edit::Entry {
        path: keys("mcp.x"),
        before: server("a"),
        after: server("b"),
        together: Together::default(),
    };
    assert_eq!(
        apply("[ui]\n", std::slice::from_ref(&edit)).unwrap(),
        "[ui]\n\n[mcp.x]\ntransport = \"stdio\"\ncommand = \"b\"\n\n[mcp.x.env]\nK = \"v\"\n"
    );
    assert_eq!(
        apply("[mcp.x]\ncommand = \"a\"\nmine = 1\n", &[edit]).unwrap(),
        "[mcp.x]\ncommand = \"b\"\nmine = 1\n"
    );
}

#[test]
fn what_cannot_be_read_is_refused() {
    let edit = [Edit::Remove { path: keys("a") }];
    for text in ["a = ", "a = 1\na = 2\n", "[a\n", "= 1"] {
        assert_eq!(apply(text, &edit), Err(EditError::NotToml), "{text:?}");
    }
    // A key that is a value where the change needs a table.
    let deeper = Edit::Set {
        path: keys("a.b"),
        value: 1.into(),
    };
    assert_eq!(apply("a = 1\n", &[deeper]), Err(EditError::Layout));
}

#[test]
fn texts_of_several_lines_are_written_on_one() {
    let value = "a\n\"b\"\\\r\u{1}";
    let out = put("[u]\nk = \"\"\"\n# x\n\"\"\" # c\n", "u.k", value);
    assert_eq!(out.lines().count(), 2);
    assert!(out.ends_with(" # c\n"));
    assert_eq!(table(&out)["u"]["k"].as_str(), Some(value));
}

/// A generator that gives the same numbers on every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }

    fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.roll(of.len())]
    }
}

/// A document in one of the many ways the same settings can be written.
fn document(dice: &mut Dice) -> String {
    let mut out = String::new();
    let mut note = 0;
    let mut comment = |dice: &mut Dice, before: &str| {
        note += 1;
        match dice.roll(3) {
            0 => format!("{before}# note {note}"),
            _ => String::new(),
        }
    };
    let line = |out: &mut String, text: String| {
        out.push_str(&text);
        out.push('\n');
    };
    let c = comment(dice, "");
    line(&mut out, c);
    if dice.roll(3) == 0 {
        line(&mut out, format!("top.a = 1{}", comment(dice, " ")));
    }
    let mut parts = vec![0, 1, 2, 3, 4];
    while !parts.is_empty() {
        let part = parts.swap_remove(dice.roll(parts.len()));
        for _ in 0..dice.roll(3) {
            line(&mut out, String::new());
        }
        let c = comment(dice, "");
        if !c.is_empty() {
            line(&mut out, c);
        }
        match part {
            0 => match dice.roll(3) {
                0 => {
                    line(&mut out, format!("[ui]{}", comment(dice, " ")));
                    line(&mut out, format!("theme = 'dark'{}", comment(dice, "\t")));
                    line(&mut out, format!("fonts.size = 12{}", comment(dice, " ")));
                }
                1 => {
                    line(&mut out, "[ui]".into());
                    line(
                        &mut out,
                        format!(
                            "fonts = {{ size = 12, face = \"a#b\" }}{}",
                            comment(dice, "")
                        ),
                    );
                }
                _ => {
                    line(&mut out, "[ui.fonts]".into());
                    line(&mut out, format!("  size = 12{}", comment(dice, "  ")));
                }
            },
            1 | 2 => {
                let name = if part == 1 { "v" } else { "w" };
                line(&mut out, format!("[q{name}]"));
                if dice.roll(2) == 0 {
                    line(&mut out, format!("on = true{}", comment(dice, " ")));
                }
                match dice.roll(3) {
                    0 => {
                        for n in 0..dice.roll(4) {
                            let c = comment(dice, "");
                            line(&mut out, c);
                            line(&mut out, format!("[[q{name}.list]]{}", comment(dice, " ")));
                            line(&mut out, format!("name = \"N{n}\"{}", comment(dice, " ")));
                            line(&mut out, format!("query = \"{n}\""));
                        }
                    }
                    1 => {
                        line(&mut out, "list = [".into());
                        for n in 0..dice.roll(4) {
                            let c = comment(dice, "  ");
                            line(&mut out, c);
                            line(
                                &mut out,
                                format!(
                                    "  {{ name = \"N{n}\", query = \"{n}\" }},{}",
                                    comment(dice, " ")
                                ),
                            );
                        }
                        line(&mut out, format!("]{}", comment(dice, " ")));
                    }
                    _ => {
                        line(
                            &mut out,
                            format!(
                                "list = [{{ name = \"N0\", query = \"0\" }}, {{name = \"N1\"}}]{}",
                                comment(dice, " ")
                            ),
                        );
                    }
                }
            }
            3 => {
                line(&mut out, format!("[s.one]{}", comment(dice, " ")));
                line(&mut out, format!("a = [1, 2]{}", comment(dice, " ")));
                line(&mut out, "[s.one.env]".into());
                line(&mut out, format!("K = \"v\"{}", comment(dice, " ")));
            }
            _ => {
                line(&mut out, "[unknown]".into());
                line(&mut out, format!("x = 1979-05-27{}", comment(dice, " ")));
            }
        }
    }
    if dice.roll(3) == 0 {
        out.truncate(out.trim_end().len());
    }
    if dice.roll(3) == 0 {
        out = out.replace('\n', "\r\n");
    }
    if dice.roll(4) == 0 {
        out.insert(0, BOM);
    }
    out
}

fn notes(text: &str) -> Vec<String> {
    let document = Document::parse(text).expect("TOML");
    let mut notes: Vec<String> = document
        .comments
        .iter()
        .map(|c| text[c.clone()].to_string())
        .collect();
    notes.sort();
    notes
}

fn shuffled_list(dice: &mut Dice, current: &[Value]) -> Vec<Value> {
    let mut list = current.to_vec();
    for _ in 0..1 + dice.roll(3) {
        match dice.roll(4) {
            0 => list.push(view(dice.pick(&["New", "Newer", "N0"]), "n")),
            1 if !list.is_empty() => {
                list.remove(dice.roll(list.len()));
            }
            2 if list.len() > 1 => {
                let at = dice.roll(list.len() - 1);
                list.swap(at, at + 1);
            }
            _ if !list.is_empty() => {
                let at = dice.roll(list.len());
                if let Some(table) = list[at].as_table_mut() {
                    let key = dice.pick(&["name", "query"]);
                    table.insert(key.into(), dice.pick(&["x", "y"]).into());
                }
            }
            _ => {}
        }
    }
    list
}

/// However a document is laid out, a change is made or nothing is, the values are the ones
/// asked for ([`apply`] checks that itself), and no comment, line ending or mark is lost.
#[test]
fn no_change_loses_a_comment_or_fails_on_a_layout() {
    for seed in 1..2000_u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut text = document(&mut dice);
        for _ in 0..3 {
            let table = table(text.trim_start_matches(BOM));
            let edit = match dice.roll(4) {
                0 => Edit::Set {
                    path: keys(dice.pick(&[
                        "ui.theme",
                        "ui.fonts.size",
                        "ui.fonts.face",
                        "ui.other.deep",
                        "top.b",
                        "qv.on",
                        "s.one.env.K",
                        "s.one.env.L",
                        "s.two.a",
                        "new.k",
                        "loose",
                    ])),
                    value: dice.pick(&["1", "it's", "a \"b\" # c"]).into(),
                },
                1 => Edit::Remove {
                    path: keys(dice.pick(&[
                        "ui.theme",
                        "ui.fonts.size",
                        "ui.fonts",
                        "ui",
                        "qv.on",
                        "qw.list",
                        "s.one",
                        "s.one.env",
                        "top.a",
                        "missing.k",
                    ])),
                },
                _ => {
                    let at = dice.pick(&["qv.list", "qw.list"]);
                    let current = value_at(&table, &keys(at))
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    Edit::List {
                        path: keys(at),
                        after: shuffled_list(&mut dice, &current),
                        before: current,
                    }
                }
            };
            let out = apply(&text, std::slice::from_ref(&edit))
                .unwrap_or_else(|e| panic!("seed {seed}: {e:?} for {edit:?} in\n{text}"));
            assert_eq!(
                notes(&out),
                notes(&text),
                "seed {seed}: {edit:?} in\n{text}\ngave\n{out}"
            );
            assert_eq!(out.starts_with(BOM), text.starts_with(BOM), "seed {seed}");
            if text.contains("\r\n") {
                assert_eq!(
                    out.matches('\n').count(),
                    out.matches("\r\n").count(),
                    "seed {seed}: {edit:?} in\n{text}\ngave\n{out:?}"
                );
            }
            text = out;
        }
    }
}
