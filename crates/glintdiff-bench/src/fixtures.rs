//! Deterministic benchmark fixtures: generated source text and scratch Git repositories.
//!
//! Everything here is derived from fixed seeds, so two runs on any machine produce the same
//! bytes and the same commits. Nothing touches the network. Repositories are built with the
//! `git` command line (the same way the test suites build theirs) into a directory the caller
//! chooses; GlintDiff then opens them like any other repository, which means its review
//! database lands in the scratch repository and never in a real one.

use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Bumped whenever generated content changes, so cached fixture repositories are rebuilt.
pub const FIXTURE_VERSION: &str = "4";

/// Branch that holds the base commit of every fixture repository.
pub const BASE_BRANCH: &str = "main";

/// Branch that holds the changes under review in every fixture repository.
pub const CHANGE_BRANCH: &str = "bench/changes";

/// Environment variable that overrides where generated repositories are kept.
pub const FIXTURES_DIR_ENV: &str = "GLINTDIFF_BENCH_FIXTURES";

/// Directory generated repositories are kept in and reused from: `$GLINTDIFF_BENCH_FIXTURES`, or
/// `glintdiff-bench-fixtures` in the system temp directory.
pub fn default_root() -> PathBuf {
    std::env::var_os(FIXTURES_DIR_ENV)
        .filter(|v| !v.is_empty())
        .map_or_else(
            || std::env::temp_dir().join("glintdiff-bench-fixtures"),
            PathBuf::from,
        )
}

/// Small, fast, seedable generator (SplitMix64). Not for anything but fixtures.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform value in `0..n` (`n` must be non-zero).
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    /// True with a probability of `per_mille / 1000`.
    pub fn chance(&mut self, per_mille: u32) -> bool {
        self.next_u64() % 1000 < u64::from(per_mille)
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const VERBS: &[&str] = &[
    "compute",
    "resolve",
    "collect",
    "merge",
    "parse",
    "render",
    "encode",
    "decode",
    "validate",
    "index",
    "schedule",
    "flush",
    "rebuild",
    "normalize",
    "snapshot",
    "reconcile",
];

const NOUNS: &[&str] = &[
    "ledger", "session", "buffer", "window", "cursor", "packet", "region", "token", "branch",
    "record", "frame", "layout", "segment", "cache", "handle", "batch",
];

const FIELDS: &[&str] = &[
    "offset", "length", "weight", "budget", "epoch", "stride", "margin", "quota",
];

/// One generated top-level item, kept as separate lines so edits can target whole lines.
fn push_rust_item(out: &mut String, rng: &mut Rng, serial: usize) {
    let verb = rng.pick(VERBS);
    let noun = rng.pick(NOUNS);
    let field_a = rng.pick(FIELDS);
    let field_b = rng.pick(FIELDS);
    match rng.below(4) {
        0 => {
            let _ = writeln!(
                out,
                "/// Holds the {noun} state used by `{verb}_{noun}_{serial}`."
            );
            let _ = writeln!(out, "#[derive(Clone, Debug, Default, PartialEq, Eq)]");
            let _ = writeln!(out, "pub struct {}{}{serial} {{", camel(noun), camel(verb));
            let _ = writeln!(out, "    pub {field_a}: u64,");
            let _ = writeln!(out, "    pub {field_b}_limit: usize,");
            let _ = writeln!(out, "    pub label: String,");
            let _ = writeln!(out, "}}");
            let _ = writeln!(out);
            let _ = writeln!(out, "impl {}{}{serial} {{", camel(noun), camel(verb));
            let _ = writeln!(out, "    pub fn new(label: &str) -> Self {{");
            let _ = writeln!(out, "        Self {{");
            let _ = writeln!(out, "            {field_a}: {},", rng.below(4096));
            let _ = writeln!(out, "            {field_b}_limit: {},", rng.below(512) + 1);
            let _ = writeln!(out, "            label: label.to_string(),");
            let _ = writeln!(out, "        }}");
            let _ = writeln!(out, "    }}");
            let _ = writeln!(out);
            let _ = writeln!(out, "    pub fn {verb}(&mut self, step: u64) -> u64 {{");
            let _ = writeln!(
                out,
                "        self.{field_a} = self.{field_a}.wrapping_mul({}).wrapping_add(step);",
                rng.below(97) + 3
            );
            let _ = writeln!(out, "        self.{field_a} % {}", rng.below(8191) + 17);
            let _ = writeln!(out, "    }}");
            let _ = writeln!(out, "}}");
        }
        1 => {
            let _ = writeln!(out, "/// Runs `{verb}` over every {noun} below `limit`.");
            let _ = writeln!(
                out,
                "pub fn {verb}_{noun}_{serial}(input: &[u64], limit: usize) -> u64 {{"
            );
            let _ = writeln!(out, "    let mut total = {}u64;", rng.below(1000));
            let _ = writeln!(
                out,
                "    for (index, value) in input.iter().enumerate().take(limit) {{"
            );
            let _ = writeln!(out, "        if value % {} == 0 {{", rng.below(13) + 2);
            let _ = writeln!(
                out,
                "            total = total.wrapping_add(value * {});",
                rng.below(251) + 1
            );
            let _ = writeln!(out, "        }} else {{");
            let _ = writeln!(
                out,
                "            total ^= index as u64 + {};",
                rng.below(65_535)
            );
            let _ = writeln!(out, "        }}");
            let _ = writeln!(out, "    }}");
            let _ = writeln!(out, "    total");
            let _ = writeln!(out, "}}");
        }
        2 => {
            let _ = writeln!(
                out,
                "// {verb} keeps the {noun} {field_a} inside its {field_b}."
            );
            let _ = writeln!(
                out,
                "fn {verb}_{noun}_{field_a}_{serial}(name: &str, {field_b}: usize) -> Option<String> {{"
            );
            let _ = writeln!(out, "    let trimmed = name.trim();");
            let _ = writeln!(
                out,
                "    if trimmed.is_empty() || trimmed.len() > {field_b} + {} {{",
                rng.below(64)
            );
            let _ = writeln!(out, "        return None;");
            let _ = writeln!(out, "    }}");
            let _ = writeln!(
                out,
                "    Some(format!(\"{noun}-{{trimmed}}-{}\"))",
                rng.below(10_000)
            );
            let _ = writeln!(out, "}}");
        }
        _ => {
            let _ = writeln!(
                out,
                "pub const {}_{}_{serial}: u64 = {};",
                upper(noun),
                upper(field_a),
                rng.below(1_000_000)
            );
            let _ = writeln!(out);
            let _ = writeln!(
                out,
                "pub fn {noun}_{field_a}_within_{serial}(value: u64) -> bool {{"
            );
            let _ = writeln!(
                out,
                "    value <= {}_{}_{serial} && value >= {}",
                upper(noun),
                upper(field_a),
                rng.below(100)
            );
            let _ = writeln!(out, "}}");
        }
    }
    let _ = writeln!(out);
}

fn camel(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn upper(word: &str) -> String {
    word.to_uppercase()
}

/// Rust-looking source of at least `target_bytes` bytes (structs, impls, functions, comments).
pub fn rust_source(seed: u64, target_bytes: usize) -> String {
    let mut rng = Rng::new(seed);
    let mut out = String::with_capacity(target_bytes + 1024);
    out.push_str("//! Generated benchmark module. Do not edit by hand.\n\n");
    out.push_str("use std::collections::HashMap;\nuse std::fmt::Write as _;\n\n");
    let mut serial = 0usize;
    while out.len() < target_bytes {
        push_rust_item(&mut out, &mut rng, serial);
        serial += 1;
    }
    out
}

/// TypeScript-looking source of at least `target_bytes` bytes.
pub fn typescript_source(seed: u64, target_bytes: usize) -> String {
    let mut rng = Rng::new(seed);
    let mut out = String::with_capacity(target_bytes + 1024);
    out.push_str(
        "// Generated benchmark module.\nimport { readFile } from \"node:fs/promises\";\n\n",
    );
    let mut serial = 0usize;
    while out.len() < target_bytes {
        let verb = rng.pick(VERBS);
        let noun = rng.pick(NOUNS);
        let field = rng.pick(FIELDS);
        if serial.is_multiple_of(3) {
            let _ = writeln!(
                out,
                "export interface {}{}{serial} {{",
                camel(noun),
                camel(verb)
            );
            let _ = writeln!(out, "  {field}: number;");
            let _ = writeln!(out, "  label: string;");
            let _ = writeln!(out, "  tags?: string[];");
            let _ = writeln!(out, "}}");
        } else if serial % 3 == 1 {
            let _ = writeln!(
                out,
                "export class {}{}{serial} {{",
                camel(verb),
                camel(noun)
            );
            let _ = writeln!(out, "  private {field} = {};", rng.below(4096));
            let _ = writeln!(out, "  {verb}(step: number): number {{");
            let _ = writeln!(
                out,
                "    this.{field} = (this.{field} * {} + step) % {};",
                rng.below(97) + 3,
                rng.below(8191) + 17
            );
            let _ = writeln!(out, "    return this.{field};");
            let _ = writeln!(out, "  }}");
            let _ = writeln!(out, "}}");
        } else {
            let _ = writeln!(
                out,
                "export async function {verb}{}{serial}(path: string, {field}: number): Promise<string> {{",
                camel(noun)
            );
            let _ = writeln!(out, "  const text = await readFile(path, \"utf8\");");
            let _ = writeln!(
                out,
                "  return text.slice(0, {field} + {}).trim();",
                rng.below(512)
            );
            let _ = writeln!(out, "}}");
        }
        let _ = writeln!(out);
        serial += 1;
    }
    out
}

/// Python-looking source of at least `target_bytes` bytes.
pub fn python_source(seed: u64, target_bytes: usize) -> String {
    let mut rng = Rng::new(seed);
    let mut out = String::with_capacity(target_bytes + 1024);
    out.push_str(
        "\"\"\"Generated benchmark module.\"\"\"\nfrom dataclasses import dataclass\n\n\n",
    );
    let mut serial = 0usize;
    while out.len() < target_bytes {
        let verb = rng.pick(VERBS);
        let noun = rng.pick(NOUNS);
        let field = rng.pick(FIELDS);
        if serial.is_multiple_of(2) {
            let _ = writeln!(out, "@dataclass");
            let _ = writeln!(out, "class {}{}{serial}:", camel(noun), camel(verb));
            let _ = writeln!(out, "    {field}: int = {}", rng.below(4096));
            let _ = writeln!(out, "    label: str = \"{noun}\"");
            let _ = writeln!(out);
            let _ = writeln!(out, "    def {verb}(self, step: int) -> int:");
            let _ = writeln!(
                out,
                "        self.{field} = (self.{field} * {} + step) % {}",
                rng.below(97) + 3,
                rng.below(8191) + 17
            );
            let _ = writeln!(out, "        return self.{field}");
        } else {
            let _ = writeln!(
                out,
                "def {verb}_{noun}_{serial}(values, {field}={}):",
                rng.below(64)
            );
            let _ = writeln!(out, "    total = 0");
            let _ = writeln!(out, "    for index, value in enumerate(values):");
            let _ = writeln!(out, "        if value % {} == 0:", rng.below(13) + 2);
            let _ = writeln!(out, "            total += value * {field}");
            let _ = writeln!(out, "        else:");
            let _ = writeln!(out, "            total ^= index + {}", rng.below(65_535));
            let _ = writeln!(out, "    return total");
        }
        let _ = writeln!(out);
        let _ = writeln!(out);
        serial += 1;
    }
    out
}

/// How [`mutate_lines`] changes a text, in parts per thousand lines.
#[derive(Clone, Copy, Debug)]
pub struct Mutation {
    /// Lines rewritten in place (a paired deletion and addition, so word-level diff has work).
    pub modify_per_mille: u32,
    /// New lines inserted after an existing line.
    pub insert_per_mille: u32,
    /// Lines dropped.
    pub delete_per_mille: u32,
}

impl Mutation {
    pub const LIGHT: Self = Self {
        modify_per_mille: 30,
        insert_per_mille: 10,
        delete_per_mille: 10,
    };
    pub const HEAVY: Self = Self {
        modify_per_mille: 350,
        insert_per_mille: 30,
        delete_per_mille: 30,
    };
}

/// Rewrites one line so it still resembles the original: digits are changed and, when the line
/// has none, a trailing marker is appended.
fn rewrite_line(line: &str, rng: &mut Rng) -> String {
    let mut out = String::with_capacity(line.len() + 8);
    let mut changed = false;
    for ch in line.chars() {
        if ch.is_ascii_digit() && rng.chance(600) {
            let digit = (ch as u8 - b'0' + 1 + rng.below(8) as u8) % 10;
            out.push((b'0' + digit) as char);
            changed = true;
        } else {
            out.push(ch);
        }
    }
    if !changed {
        let _ = write!(out, " // rev{}", rng.below(1000));
    }
    out
}

/// Applies `mutation` line by line. Blank lines are left alone so the result stays readable.
pub fn mutate_lines(text: &str, seed: u64, mutation: Mutation) -> String {
    let mut rng = Rng::new(seed);
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    for line in text.split_inclusive('\n') {
        let (body, newline) = match line.strip_suffix('\n') {
            Some(body) => (body, "\n"),
            None => (line, ""),
        };
        if body.trim().is_empty() {
            out.push_str(line);
            continue;
        }
        if rng.chance(mutation.delete_per_mille) {
            continue;
        }
        if rng.chance(mutation.modify_per_mille) {
            out.push_str(&rewrite_line(body, &mut rng));
            out.push_str(newline);
        } else {
            out.push_str(line);
        }
        if rng.chance(mutation.insert_per_mille) {
            let indent: String = body.chars().take_while(|c| c.is_whitespace()).collect();
            let _ = writeln!(out, "{indent}// inserted note {}", rng.below(100_000));
        }
    }
    out
}

/// [`mutate_lines`], falling back to one small edit when the dice left a short text untouched,
/// so a file meant to be modified always is.
pub fn mutate_lines_surely(text: &str, seed: u64, mutation: Mutation) -> String {
    let changed = mutate_lines(text, seed, mutation);
    if changed == text {
        edit_regions(text, seed, 1, 2)
    } else {
        changed
    }
}

/// Rewrites `regions` short runs of lines and leaves the rest untouched: a small diff in a big file.
pub fn edit_regions(text: &str, seed: u64, regions: usize, lines_per_region: usize) -> String {
    let mut rng = Rng::new(seed);
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    if lines.is_empty() || regions == 0 {
        return text.to_string();
    }
    let stride = (lines.len() / regions).max(1);
    let mut out = String::with_capacity(text.len() + 1024);
    for (idx, line) in lines.iter().enumerate() {
        let in_region = idx % stride >= stride / 2 && idx % stride < stride / 2 + lines_per_region;
        let body = line.strip_suffix('\n').unwrap_or(line);
        if in_region && !body.trim().is_empty() {
            out.push_str(&rewrite_line(body, &mut rng));
            if line.ends_with('\n') {
                out.push('\n');
            }
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Minified-looking JavaScript of about `total_bytes`, broken into lines of about `line_len`
/// bytes. Pass `usize::MAX` as `line_len` for a single line.
pub fn minified_js(seed: u64, total_bytes: usize, line_len: usize) -> String {
    let mut rng = Rng::new(seed);
    let mut out = String::with_capacity(total_bytes + 128);
    let mut line_start = 0usize;
    let mut serial = 0usize;
    while out.len() < total_bytes {
        let a = rng.below(26) as u8 + b'a';
        let b = rng.below(26) as u8 + b'a';
        let _ = write!(
            out,
            "function {}{serial}({},{}){{return {}*{}+{}%{}}};",
            a as char,
            a as char,
            b as char,
            a as char,
            rng.below(9973) + 1,
            b as char,
            rng.below(97) + 2
        );
        serial += 1;
        if out.len() - line_start >= line_len {
            out.push('\n');
            line_start = out.len();
        }
    }
    out.push('\n');
    out
}

/// Changes about `per_mille` of the numeric literals in minified JavaScript, keeping line breaks.
pub fn mutate_minified(text: &str, seed: u64, per_mille: u32) -> String {
    let mut rng = Rng::new(seed);
    let mut out = String::with_capacity(text.len());
    let mut in_number = false;
    let mut rewrite = false;
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            if !in_number {
                in_number = true;
                rewrite = rng.chance(per_mille);
            }
            if rewrite {
                out.push((b'0' + ((ch as u8 - b'0' + 3) % 10)) as char);
            } else {
                out.push(ch);
            }
        } else {
            in_number = false;
            out.push(ch);
        }
    }
    out
}

fn hex_digest(rng: &mut Rng) -> String {
    let mut out = String::with_capacity(64);
    for _ in 0..4 {
        let _ = write!(out, "{:016x}", rng.next_u64());
    }
    out
}

/// `Cargo.lock`-shaped text with `packages` entries. `bump_per_mille` of them get a different
/// version and checksum than with `bump_per_mille == 0`, which is how the changed side is made.
pub fn cargo_lockfile(seed: u64, packages: usize, bump_per_mille: u32) -> String {
    let mut rng = Rng::new(seed);
    let mut bump = Rng::new(seed ^ 0xB0B0);
    let mut out = String::with_capacity(packages * 220);
    out.push_str("# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n");
    for idx in 0..packages {
        let (major, minor, patch) = (rng.below(4), rng.below(30), rng.below(40));
        let checksum = hex_digest(&mut rng);
        let dep_count = rng.below(5);
        let deps: Vec<usize> = (0..dep_count).map(|_| rng.below(packages)).collect();
        let bumped = bump_per_mille > 0 && bump.chance(bump_per_mille);
        let _ = writeln!(out, "[[package]]");
        let _ = writeln!(out, "name = \"bench-crate-{idx}\"");
        if bumped {
            let _ = writeln!(out, "version = \"{major}.{minor}.{}\"", patch + 1);
        } else {
            let _ = writeln!(out, "version = \"{major}.{minor}.{patch}\"");
        }
        let _ = writeln!(
            out,
            "source = \"registry+https://github.com/rust-lang/crates.io-index\""
        );
        if bumped {
            let _ = writeln!(out, "checksum = \"{}\"", hex_digest(&mut bump));
        } else {
            let _ = writeln!(out, "checksum = \"{checksum}\"");
        }
        if !deps.is_empty() {
            let _ = writeln!(out, "dependencies = [");
            for dep in deps {
                let _ = writeln!(out, " \"bench-crate-{dep}\",");
            }
            let _ = writeln!(out, "]");
        }
        let _ = writeln!(out);
    }
    out
}

/// `package-lock.json`-shaped text with `packages` entries (see [`cargo_lockfile`] for `bump`).
pub fn npm_lockfile(seed: u64, packages: usize, bump_per_mille: u32) -> String {
    let mut rng = Rng::new(seed);
    let mut bump = Rng::new(seed ^ 0xB0B0);
    let mut out = String::with_capacity(packages * 260);
    out.push_str("{\n  \"name\": \"bench\",\n  \"lockfileVersion\": 3,\n  \"packages\": {\n");
    for idx in 0..packages {
        let (major, minor, patch) = (rng.below(20), rng.below(30), rng.below(40));
        let integrity = hex_digest(&mut rng);
        let bumped = bump_per_mille > 0 && bump.chance(bump_per_mille);
        let version = if bumped {
            format!("{major}.{minor}.{}", patch + 1)
        } else {
            format!("{major}.{minor}.{patch}")
        };
        let integrity = if bumped {
            hex_digest(&mut bump)
        } else {
            integrity
        };
        let _ = writeln!(out, "    \"node_modules/bench-pkg-{idx}\": {{");
        let _ = writeln!(out, "      \"version\": \"{version}\",");
        let _ = writeln!(
            out,
            "      \"resolved\": \"https://registry.npmjs.org/bench-pkg-{idx}/-/bench-pkg-{idx}-{version}.tgz\","
        );
        let _ = writeln!(out, "      \"integrity\": \"sha512-{integrity}\",");
        let _ = writeln!(out, "      \"dev\": true");
        let comma = if idx + 1 == packages { "" } else { "," };
        let _ = writeln!(out, "    }}{comma}");
    }
    out.push_str("  }\n}\n");
    out
}

/// Rust source whose lines are each about `line_len` bytes: long string tables, which is the
/// worst case for the word-level diff as long as the lines stay under its length cap.
pub fn long_line_source(seed: u64, lines: usize, line_len: usize) -> String {
    let mut rng = Rng::new(seed);
    let mut out = String::with_capacity(lines * (line_len + 32));
    out.push_str("pub const TABLE: &[&str] = &[\n");
    for _ in 0..lines {
        out.push_str("    \"");
        let start = out.len();
        while out.len() - start < line_len {
            let _ = write!(
                out,
                "{} {} {} ",
                rng.pick(VERBS),
                rng.pick(NOUNS),
                rng.below(100_000)
            );
        }
        out.push_str("\",\n");
    }
    out.push_str("];\n");
    out
}

/// Binary content (PNG signature, then bytes that include NULs) of `len` bytes.
pub fn binary_blob(seed: u64, len: usize) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    let mut out = Vec::with_capacity(len + 8);
    out.extend_from_slice(&[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D,
    ]);
    while out.len() < len {
        out.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    out.truncate(len.max(12));
    out
}

/// Old and new text of one file, for benchmarks that work on text and need no repository.
#[derive(Clone, Debug)]
pub struct TextPair {
    pub path: &'static str,
    pub old: String,
    pub new: String,
}

/// The text fixtures. Each one isolates a different cost in the diff and syntax code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKind {
    /// 8 KiB Rust file with a light edit: the everyday case.
    Small,
    /// 200 KiB Rust file, heavily edited. Under the syntax-highlighting cap.
    Medium,
    /// 1.5 MiB Rust file with tens of thousands of changed lines. Under the load cap.
    Huge,
    /// 1.5 MiB Rust file with a handful of small edits: a small diff in a big file.
    SparseLarge,
    /// 300 lines of about 1,900 bytes each, half of them rewritten.
    LongLines,
    /// 1.5 MiB of minified JavaScript on a single line.
    MinifiedOneLine,
    /// `Cargo.lock` with 1,200 packages, a quarter of them bumped.
    Lockfile,
}

impl TextKind {
    pub const ALL: [Self; 7] = [
        Self::Small,
        Self::Medium,
        Self::Huge,
        Self::SparseLarge,
        Self::LongLines,
        Self::MinifiedOneLine,
        Self::Lockfile,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Huge => "huge",
            Self::SparseLarge => "sparse-large",
            Self::LongLines => "long-lines",
            Self::MinifiedOneLine => "minified-one-line",
            Self::Lockfile => "lockfile",
        }
    }
}

const KIB: usize = 1024;
const MIB: usize = 1024 * 1024;

/// Builds the old and new text of a text fixture.
pub fn text_pair(kind: TextKind) -> TextPair {
    match kind {
        TextKind::Small => {
            let old = rust_source(11, 8 * KIB);
            let new = mutate_lines(&old, 12, Mutation::LIGHT);
            TextPair {
                path: "src/small.rs",
                old,
                new,
            }
        }
        TextKind::Medium => {
            let old = rust_source(21, 200 * KIB);
            let new = mutate_lines(&old, 22, Mutation::HEAVY);
            TextPair {
                path: "src/medium.rs",
                old,
                new,
            }
        }
        TextKind::Huge => {
            let old = rust_source(31, 3 * MIB / 2);
            let new = mutate_lines(&old, 32, Mutation::HEAVY);
            TextPair {
                path: "src/huge.rs",
                old,
                new,
            }
        }
        TextKind::SparseLarge => {
            let old = rust_source(41, 3 * MIB / 2);
            let new = edit_regions(&old, 42, 5, 3);
            TextPair {
                path: "src/sparse.rs",
                old,
                new,
            }
        }
        TextKind::LongLines => {
            let old = long_line_source(51, 300, 1900);
            let new = mutate_lines(
                &old,
                52,
                Mutation {
                    modify_per_mille: 500,
                    insert_per_mille: 0,
                    delete_per_mille: 0,
                },
            );
            TextPair {
                path: "src/long_strings.rs",
                old,
                new,
            }
        }
        TextKind::MinifiedOneLine => {
            let old = minified_js(61, 3 * MIB / 2, usize::MAX);
            let new = mutate_minified(&old, 62, 50);
            TextPair {
                path: "dist/app.min.js",
                old,
                new,
            }
        }
        TextKind::Lockfile => TextPair {
            path: "Cargo.lock",
            old: cargo_lockfile(71, 1200, 0),
            new: cargo_lockfile(71, 1200, 250),
        },
    }
}

/// The generated repositories. Each has a base commit on `main`, the changes under review
/// committed on `bench/changes` (checked out), and a few uncommitted edits on top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepoKind {
    /// A dozen small files, four of them changed. The startup floor.
    Small,
    /// One 1.5 MiB file with tens of thousands of changed lines, plus a file over the 2 MiB
    /// load cap, a 200 KiB file that is still syntax highlighted, and a sparse edit in a big file.
    HugeFile,
    /// 5,000 files, 3,000 of them changed (modified, added, deleted and renamed).
    ManyFiles,
    /// Minified JavaScript, very long lines, a generated file, lockfiles and binary files (one
    /// of them over the 2 MiB load cap).
    Pathological,
    /// A generated history: 300 commits that touch one file, for the commit log, a file's
    /// history and its dossier, and for the blame of a viewport and of the whole file.
    History,
    /// Branches with a divergence, a merge and one branch past the ahead/behind cap, for
    /// the `refs` criterion target.
    Refs,
}

impl RepoKind {
    /// The fixtures the end-to-end runner measures by default. `History` is built on request
    /// for the `history` criterion target and the frontends' blame step, not measured by the
    /// runner.
    pub const ALL: [Self; 4] = [
        Self::Small,
        Self::HugeFile,
        Self::ManyFiles,
        Self::Pathological,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::HugeFile => "huge-file",
            Self::ManyFiles => "many-files",
            Self::Pathological => "pathological",
            Self::History => "history",
            Self::Refs => "refs",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        // `History` and `Refs` are not measured by the runner but are still built by
        // `fixtures --fixture`.
        Self::ALL
            .into_iter()
            .chain([Self::History, Self::Refs])
            .find(|kind| kind.name() == name)
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Small => "12 small files, 4 changed",
            Self::HugeFile => {
                "1.5 MiB file with tens of thousands of changed lines, plus a 3 MiB file over the load cap"
            }
            Self::ManyFiles => "5,000 files, 3,000 changed (modified, added, deleted, renamed)",
            Self::Pathological => {
                "minified JS, very long lines, generated file, lockfiles, binary files"
            }
            Self::History => "300 commits touching one file, then a review of it",
            Self::Refs => {
                "1,050 commits on a branch past the count cap, plus a divergence and a merge"
            }
        }
    }
}

/// A generated repository on disk.
#[derive(Clone, Debug)]
pub struct FixtureRepo {
    pub kind: RepoKind,
    pub path: PathBuf,
}

/// Number of files in the [`RepoKind::ManyFiles`] base commit.
pub const MANY_FILES_TOTAL: usize = 5000;
/// Files modified on the change branch of [`RepoKind::ManyFiles`].
pub const MANY_FILES_MODIFIED: usize = 2400;
/// Files added on the change branch of [`RepoKind::ManyFiles`].
pub const MANY_FILES_ADDED: usize = 300;
/// Files deleted on the change branch of [`RepoKind::ManyFiles`].
pub const MANY_FILES_DELETED: usize = 200;
/// Files renamed (with a small edit) on the change branch of [`RepoKind::ManyFiles`].
pub const MANY_FILES_RENAMED: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManyFilesChange {
    Modify,
    Delete,
    Rename,
}

/// What happens to the `slot`-th touched file: a repeating pattern of 27 with 24
/// modifications, 2 deletions and 1 rename, which is the ratio of the three counts.
fn many_files_change(slot: usize) -> ManyFilesChange {
    match slot % 27 {
        12 | 25 => ManyFilesChange::Delete,
        26 => ManyFilesChange::Rename,
        _ => ManyFilesChange::Modify,
    }
}

fn many_files_path(idx: usize) -> String {
    format!(
        "crates/pkg{:02}/src/mod{}/file{}.rs",
        idx / 100,
        (idx / 10) % 10,
        idx % 10
    )
}

fn run_git(repo: &Path, args: &[&str]) -> io::Result<()> {
    let output = Command::new("git")
        // Fixed identity, dates and settings, and no global or system configuration, so commits
        // are identical on every machine and nothing of the user's own Git set-up (signing,
        // hooks, line endings, a global ignore file that would drop `*.bin` or `dist/`) applies.
        .args([
            "-c",
            "user.name=GlintDiff Bench",
            "-c",
            "user.email=bench@glintdiff.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "gc.auto=0",
            "-c",
            "advice.detachedHead=false",
        ])
        .args(args)
        .current_dir(repo)
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output()
        .map_err(|e| io::Error::other(format!("could not run git (is it on PATH?): {e}")))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "git {} failed in {}: {}",
            args.join(" "),
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

fn write_file(repo: &Path, rel: &str, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    let path = repo.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)
}

fn commit_all(repo: &Path, message: &str) -> io::Result<()> {
    run_git(repo, &["add", "-A"])?;
    run_git(repo, &["commit", "--quiet", "--no-verify", "-m", message])
}

fn stamp_path(root: &Path, kind: RepoKind) -> PathBuf {
    root.join(format!("{}.stamp", kind.name()))
}

/// Builds `kind` under `root/<name>`, or reuses the repository a previous call left there.
///
/// A stamp file beside the repository records [`FIXTURE_VERSION`]; a missing or different stamp
/// rebuilds the repository from scratch.
pub fn ensure_repo(kind: RepoKind, root: &Path) -> io::Result<FixtureRepo> {
    let path = root.join(kind.name());
    let stamp = stamp_path(root, kind);
    if path.join(".git").exists()
        && std::fs::read_to_string(&stamp).is_ok_and(|v| v.trim() == FIXTURE_VERSION)
    {
        return Ok(FixtureRepo { kind, path });
    }
    if path.exists() {
        std::fs::remove_dir_all(&path)?;
    }
    let _ = std::fs::remove_file(&stamp);
    std::fs::create_dir_all(&path)?;
    build_repo(kind, &path)?;
    std::fs::write(&stamp, FIXTURE_VERSION)?;
    Ok(FixtureRepo { kind, path })
}

/// Builds `kind` into the empty directory `repo`.
pub fn build_repo(kind: RepoKind, repo: &Path) -> io::Result<()> {
    run_git(repo, &["init", "--quiet", "-b", BASE_BRANCH])?;
    match kind {
        RepoKind::Small => build_small(repo),
        RepoKind::HugeFile => build_huge_file(repo),
        RepoKind::ManyFiles => build_many_files(repo),
        RepoKind::Pathological => build_pathological(repo),
        RepoKind::History => build_history(repo),
        RepoKind::Refs => build_refs(repo),
    }
}

/// Commits the history fixture generates, all touching `src/history.rs`.
pub const HISTORY_COMMITS: usize = 300;

fn build_history(repo: &Path) -> io::Result<()> {
    // Longer than a blame viewport (about 1,500 lines), so a viewport and the whole file are
    // different work.
    let base = rust_source(700, 40 * KIB);
    write_file(repo, "src/history.rs", &base)?;
    write_file(repo, "README.md", "# History benchmark fixture\n")?;
    commit_all(repo, "base")?;
    let mut text = base;
    for i in 0..HISTORY_COMMITS {
        text = mutate_lines_surely(&text, 800 + i as u64, Mutation::LIGHT);
        write_file(repo, "src/history.rs", &text)?;
        commit_all(repo, &format!("change {i}"))?;
    }
    // A review of the file, for the frontends' blame step: one committed change on the branch
    // every fixture keeps its changes on.
    start_change_branch(repo)?;
    text = mutate_lines_surely(&text, 900, Mutation::LIGHT);
    write_file(repo, "src/history.rs", &text)?;
    commit_all(repo, "feat: change the history file")
}

/// Commits the `refs` fixture's cap branch generates, one more than the count cap.
pub const REFS_CAP_COMMITS: usize = 1_050;

/// Shared commits the `refs` fixture's main branch has beyond its base.
pub const REFS_SHARED_COMMITS: usize = 50_000;

fn build_refs(repo: &Path) -> io::Result<()> {
    // A shared history large enough that a walk of it per row would be visibly wrong, built
    // with fast-import so the fixture is generated in seconds. Main has 50,000 commits; the
    // branches below diverge at fixed points, one merges main back in, one reaches the cap.
    let mut script = String::new();
    let base_time = 1_600_000_000i64;
    for i in 1..=REFS_SHARED_COMMITS {
        let message = format!("main {i}\n");
        write!(
            script,
            "commit refs/heads/main\nmark :{i}\ncommitter GlintDiff Bench <bench@glintdiff.invalid> {} +0000\ndata {}\n{message}\n",
            base_time + i as i64,
            message.len(),
        )
        .unwrap();
    }
    let mut mark = REFS_SHARED_COMMITS;
    let mut branch = |script: &mut String,
                      name: &str,
                      from: usize,
                      commits: usize,
                      prefix: &str|
     -> usize {
        for n in 0..commits {
            mark += 1;
            let message = format!("{prefix} {n}\n");
            let from_line = if n == 0 {
                format!("from :{from}\n")
            } else {
                String::new()
            };
            write!(
                script,
                "commit refs/heads/{name}\nmark :{mark}\ncommitter GlintDiff Bench <bench@glintdiff.invalid> {} +0000\ndata {}\n{message}{from_line}\n",
                base_time + REFS_SHARED_COMMITS as i64 + mark as i64,
                message.len(),
            )
            .unwrap();
        }
        mark
    };

    // 3 ahead of the fork.
    branch(
        &mut script,
        "bench/diverged",
        REFS_SHARED_COMMITS - 10,
        3,
        "diverged",
    );
    // Past the 999 cap: 1,050 unique commits.
    branch(
        &mut script,
        "bench/cap",
        REFS_SHARED_COMMITS - 10,
        REFS_CAP_COMMITS,
        "cap",
    );
    // Four commits and a merge of main at five commits back: 5 ahead, 5 behind the final main.
    let merged_tip = branch(
        &mut script,
        "bench/merged",
        REFS_SHARED_COMMITS - 10,
        4,
        "merged",
    );
    let merge_at = REFS_SHARED_COMMITS - 5;
    write!(
        script,
        "reset refs/heads/merge-point\nfrom :{merge_at}\n\ncommit refs/heads/bench/merged\nmark :{}\ncommitter GlintDiff Bench <bench@glintdiff.invalid> {} +0000\ndata {}\nmerge main\nfrom :{merged_tip}\nmerge refs/heads/merge-point\n\nreset refs/heads/merge-point\n\n",
        mark + 1,
        base_time + REFS_SHARED_COMMITS as i64 + mark as i64 + 10,
        "merge main\n".len(),
    )
    .unwrap();
    write!(
        script,
        "reset refs/heads/old\nfrom :{}\n\ndone\n",
        REFS_SHARED_COMMITS - 3
    )
    .unwrap();
    fast_import(repo, &script)?;

    run_git(repo, &["tag", "v1.0.0"])?;
    run_git(repo, &["tag", "-a", "v1.1.0", "-m", "Release 1.1.0"])?;
    Ok(())
}

fn fast_import(repo: &Path, script: &str) -> io::Result<()> {
    let mut child = Command::new("git")
        .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .arg("fast-import")
        .arg("--quiet")
        .current_dir(repo)
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(script.as_bytes())?;
    let out = child.wait_with_output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "git fast-import failed: {}",
            String::from_utf8_lossy(&out.stderr)
        )))
    }
}

fn start_change_branch(repo: &Path) -> io::Result<()> {
    run_git(repo, &["checkout", "--quiet", "-b", CHANGE_BRANCH])
}

fn build_small(repo: &Path) -> io::Result<()> {
    let sources: Vec<String> = (0..12).map(|i| rust_source(100 + i, 3 * KIB)).collect();
    for (i, source) in sources.iter().enumerate() {
        write_file(repo, &format!("src/module_{i}.rs"), source)?;
    }
    write_file(repo, "README.md", "# Small benchmark fixture\n")?;
    commit_all(repo, "base")?;

    start_change_branch(repo)?;
    for (i, source) in sources.iter().enumerate().take(3) {
        let changed = mutate_lines_surely(source, 200 + i as u64, Mutation::LIGHT);
        write_file(repo, &format!("src/module_{i}.rs"), changed)?;
    }
    write_file(repo, "src/added.rs", rust_source(300, 2 * KIB))?;
    commit_all(repo, "feat: small change set")?;

    // Uncommitted work on top, so the working-tree path of the default diff target is used.
    let dirty = mutate_lines_surely(&sources[5], 400, Mutation::LIGHT);
    write_file(repo, "src/module_5.rs", dirty)?;
    write_file(repo, "src/untracked.rs", rust_source(500, KIB))
}

fn build_huge_file(repo: &Path) -> io::Result<()> {
    let huge = text_pair(TextKind::Huge);
    let medium = text_pair(TextKind::Medium);
    let sparse = text_pair(TextKind::SparseLarge);
    let oversize_old = rust_source(81, 3 * MIB);
    let oversize_new = mutate_lines(&oversize_old, 82, Mutation::LIGHT);
    let helper = rust_source(91, 4 * KIB);

    write_file(repo, huge.path, &huge.old)?;
    write_file(repo, medium.path, &medium.old)?;
    write_file(repo, sparse.path, &sparse.old)?;
    write_file(repo, "src/oversize.rs", &oversize_old)?;
    write_file(repo, "src/helper.rs", &helper)?;
    commit_all(repo, "base")?;

    start_change_branch(repo)?;
    write_file(repo, huge.path, &huge.new)?;
    write_file(repo, medium.path, &medium.new)?;
    write_file(repo, sparse.path, &sparse.new)?;
    write_file(repo, "src/oversize.rs", &oversize_new)?;
    write_file(
        repo,
        "src/helper.rs",
        mutate_lines(&helper, 92, Mutation::LIGHT),
    )?;
    commit_all(repo, "feat: rewrite the big modules")
}

fn build_many_files(repo: &Path) -> io::Result<()> {
    let source_for = |idx: usize| rust_source(10_000 + idx as u64, 2 * KIB + (idx % 7) * 300);
    for idx in 0..MANY_FILES_TOTAL {
        write_file(repo, &many_files_path(idx), source_for(idx))?;
    }
    commit_all(repo, "base")?;

    start_change_branch(repo)?;
    // Three files in every five are touched, so every folder of the tree has changes. Within
    // the touched files, deletions and renames are spread evenly between the modifications.
    let touched = MANY_FILES_MODIFIED + MANY_FILES_DELETED + MANY_FILES_RENAMED;
    let candidates = (0..MANY_FILES_TOTAL).filter(|idx| idx % 5 < 3);
    for (slot, idx) in candidates.take(touched).enumerate() {
        let rel = many_files_path(idx);
        match many_files_change(slot) {
            ManyFilesChange::Modify => {
                let changed =
                    mutate_lines_surely(&source_for(idx), 20_000 + idx as u64, Mutation::LIGHT);
                write_file(repo, &rel, changed)?;
            }
            ManyFilesChange::Delete => std::fs::remove_file(repo.join(&rel))?,
            ManyFilesChange::Rename => {
                let target = rel.replace("/file", "/moved_file");
                let changed = edit_regions(&source_for(idx), 30_000 + idx as u64, 1, 2);
                std::fs::remove_file(repo.join(&rel))?;
                write_file(repo, &target, changed)?;
            }
        }
    }
    for idx in 0..MANY_FILES_ADDED {
        let rel = format!("crates/pkg{:02}/src/added/new{}.rs", idx % 50, idx / 50);
        write_file(repo, &rel, rust_source(40_000 + idx as u64, 2 * KIB))?;
    }
    commit_all(repo, "feat: sweep across the workspace")?;

    for idx in [1usize, 3, 5, 7, 9] {
        let changed = mutate_lines_surely(&source_for(idx), 50_000 + idx as u64, Mutation::LIGHT);
        write_file(repo, &many_files_path(idx), changed)?;
    }
    for idx in 0..3 {
        write_file(
            repo,
            &format!("scratch/untracked_{idx}.rs"),
            rust_source(60_000 + idx, KIB),
        )?;
    }
    Ok(())
}

fn build_pathological(repo: &Path) -> io::Result<()> {
    let one_line = text_pair(TextKind::MinifiedOneLine);
    let long_lines = text_pair(TextKind::LongLines);
    let lock = text_pair(TextKind::Lockfile);
    let vendor_old = minified_js(101, MIB, 25_000);
    let vendor_new = mutate_minified(&vendor_old, 102, 20);
    let generated_old = format!(
        "// @generated by bench-codegen\n{}",
        rust_source(111, 600 * KIB)
    );
    let generated_new = mutate_lines(&generated_old, 112, Mutation::LIGHT);
    let main_old = rust_source(121, 4 * KIB);

    write_file(
        repo,
        ".gitattributes",
        "gen/** linguist-generated=true\ndist/** linguist-vendored=true\n",
    )?;
    write_file(repo, one_line.path, &one_line.old)?;
    write_file(repo, "dist/vendor.min.js", &vendor_old)?;
    write_file(repo, long_lines.path, &long_lines.old)?;
    write_file(repo, "gen/schema.generated.rs", &generated_old)?;
    write_file(repo, lock.path, &lock.old)?;
    write_file(repo, "package-lock.json", npm_lockfile(131, 3000, 0))?;
    write_file(repo, "assets/logo.png", binary_blob(141, 300 * KIB))?;
    write_file(repo, "assets/data.bin", binary_blob(151, 3 * MIB))?;
    write_file(repo, "assets/removed.bin", binary_blob(161, 64 * KIB))?;
    write_file(repo, "src/main.rs", &main_old)?;
    commit_all(repo, "base")?;

    start_change_branch(repo)?;
    write_file(repo, one_line.path, &one_line.new)?;
    write_file(repo, "dist/vendor.min.js", &vendor_new)?;
    write_file(repo, long_lines.path, &long_lines.new)?;
    write_file(repo, "gen/schema.generated.rs", &generated_new)?;
    write_file(repo, lock.path, &lock.new)?;
    write_file(repo, "package-lock.json", npm_lockfile(131, 3000, 200))?;
    write_file(repo, "assets/logo.png", binary_blob(142, 300 * KIB))?;
    write_file(repo, "assets/data.bin", binary_blob(152, 3 * MIB))?;
    write_file(repo, "assets/new.bin", binary_blob(171, 100 * KIB))?;
    std::fs::remove_file(repo.join("assets/removed.bin"))?;
    write_file(
        repo,
        "src/main.rs",
        mutate_lines(&main_old, 122, Mutation::LIGHT),
    )?;
    commit_all(repo, "chore: regenerate bundles, lockfiles and assets")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generators_are_deterministic() {
        assert_eq!(rust_source(7, 4 * KIB), rust_source(7, 4 * KIB));
        assert_ne!(rust_source(7, 4 * KIB), rust_source(8, 4 * KIB));
        assert_eq!(cargo_lockfile(1, 50, 250), cargo_lockfile(1, 50, 250));
        assert_eq!(binary_blob(3, 4096), binary_blob(3, 4096));
        let text = rust_source(9, 8 * KIB);
        assert_eq!(
            mutate_lines(&text, 1, Mutation::HEAVY),
            mutate_lines(&text, 1, Mutation::HEAVY)
        );
    }

    #[test]
    fn a_file_meant_to_be_modified_always_is() {
        let never = Mutation {
            modify_per_mille: 0,
            insert_per_mille: 0,
            delete_per_mille: 0,
        };
        let text = rust_source(3, 2 * KIB);
        assert_eq!(mutate_lines(&text, 1, never), text);
        let changed = mutate_lines_surely(&text, 1, never);
        assert_ne!(changed, text);
        assert_eq!(changed.lines().count(), text.lines().count());
    }

    #[test]
    fn generators_reach_their_target_size() {
        assert!(rust_source(1, 64 * KIB).len() >= 64 * KIB);
        assert!(typescript_source(1, 64 * KIB).len() >= 64 * KIB);
        assert!(python_source(1, 64 * KIB).len() >= 64 * KIB);
        assert_eq!(binary_blob(1, 4096).len(), 4096);
        assert!(binary_blob(1, 4096).contains(&0));
    }

    #[test]
    fn lockfile_bump_only_changes_versions_and_checksums() {
        let old = cargo_lockfile(5, 200, 0);
        let new = cargo_lockfile(5, 200, 250);
        assert_ne!(old, new);
        assert_eq!(old.lines().count(), new.lines().count());
        let changed = old.lines().zip(new.lines()).filter(|(a, b)| a != b).count();
        assert!(changed > 0 && changed < old.lines().count() / 4);
        for (a, b) in old.lines().zip(new.lines()).filter(|(a, b)| a != b) {
            assert!(
                a.starts_with("version") || a.starts_with("checksum"),
                "{a} / {b}"
            );
        }
    }

    /// Lines of `old` that no longer appear in `new` (compared as multisets): a cheap lower
    /// bound on the deleted lines of a diff.
    fn lines_gone(old: &str, new: &str) -> usize {
        let mut counts: std::collections::HashMap<&str, isize> = std::collections::HashMap::new();
        for line in old.lines() {
            *counts.entry(line).or_default() += 1;
        }
        for line in new.lines() {
            *counts.entry(line).or_default() -= 1;
        }
        counts
            .values()
            .filter(|c| **c > 0)
            .map(|c| *c as usize)
            .sum()
    }

    #[test]
    fn huge_fixture_has_tens_of_thousands_of_changed_lines_under_the_load_cap() {
        let pair = text_pair(TextKind::Huge);
        assert!(pair.old.len() < glintdiff_core::MAX_FILE_BYTES);
        assert!(pair.new.len() < glintdiff_core::MAX_FILE_BYTES);
        assert!(pair.old.len() > glintdiff_core::MAX_SYNTAX_HIGHLIGHT_BYTES);
        let gone = lines_gone(&pair.old, &pair.new);
        assert!(gone >= 10_000, "only {gone} lines changed");
    }

    #[test]
    fn long_line_fixtures_are_long() {
        let one_line = text_pair(TextKind::MinifiedOneLine);
        assert_eq!(one_line.old.lines().count(), 1);
        assert!(one_line.old.len() >= MIB);
        assert_ne!(one_line.old, one_line.new);
        assert_eq!(one_line.old.len(), one_line.new.len());
        let long = text_pair(TextKind::LongLines);
        assert!(long.old.lines().filter(|l| l.len() >= 1900).count() >= 300);
        assert!(lines_gone(&long.old, &long.new) >= 100);
    }

    #[test]
    fn sparse_edit_touches_few_lines() {
        let old = rust_source(41, 64 * KIB);
        let new = edit_regions(&old, 42, 5, 3);
        assert_eq!(old.lines().count(), new.lines().count());
        assert!((1..=15).contains(&lines_gone(&old, &new)));
    }

    #[test]
    fn repo_kinds_round_trip_by_name() {
        for kind in RepoKind::ALL {
            assert_eq!(RepoKind::parse(kind.name()), Some(kind));
        }
        assert_eq!(RepoKind::parse("nope"), None);
    }

    #[test]
    fn many_files_counts_add_up() {
        let touched = MANY_FILES_MODIFIED + MANY_FILES_DELETED + MANY_FILES_RENAMED;
        // Three files in five are candidates; there must be enough of them.
        assert!(touched <= (0..MANY_FILES_TOTAL).filter(|i| i % 5 < 3).count());
        let count = |kind| {
            (0..touched)
                .filter(|s| many_files_change(*s) == kind)
                .count()
        };
        assert_eq!(count(ManyFilesChange::Modify), MANY_FILES_MODIFIED);
        assert_eq!(count(ManyFilesChange::Delete), MANY_FILES_DELETED);
        assert_eq!(count(ManyFilesChange::Rename), MANY_FILES_RENAMED);
        assert_eq!(touched + MANY_FILES_ADDED, 3000);
        let paths: std::collections::HashSet<String> =
            (0..MANY_FILES_TOTAL).map(many_files_path).collect();
        assert_eq!(paths.len(), MANY_FILES_TOTAL);
    }
}
