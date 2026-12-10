//! Smart file triage classification and `.gitattributes` `linguist-*` rule evaluation.

use std::path::Path;

use globset::{Glob, GlobMatcher};
use serde::{Deserialize, Serialize};

use crate::git::FileChangeStat;

/// Deterministic triage buckets, in the order they are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageBucket {
    /// Dynamically elevated when a file has stale hunks, flagged status, or addressed comments.
    StaleOrFlagged,
    Source,
    Tests,
    ConfigAndBuild,
    Docs,
    /// Collapsed by default in the file navigator.
    GeneratedOrBinary,
}

impl TriageBucket {
    /// Human-readable group heading.
    pub fn label(self) -> &'static str {
        match self {
            Self::StaleOrFlagged => "Stale / Flagged",
            Self::Source => "Source",
            Self::Tests => "Tests",
            Self::ConfigAndBuild => "Config & Build",
            Self::Docs => "Docs",
            Self::GeneratedOrBinary => "Generated / Lockfiles / Binary",
        }
    }

    /// Whether this bucket starts collapsed by default in the UI.
    pub fn collapsed_by_default(self) -> bool {
        matches!(self, Self::GeneratedOrBinary)
    }

    /// Canonical display order for all triage buckets.
    pub const ALL: [TriageBucket; 6] = [
        TriageBucket::StaleOrFlagged,
        TriageBucket::Source,
        TriageBucket::Tests,
        TriageBucket::ConfigAndBuild,
        TriageBucket::Docs,
        TriageBucket::GeneratedOrBinary,
    ];
}

/// Attribute overrides parsed from `.gitattributes` / `.git/info/attributes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinguistFlags {
    pub generated: Option<bool>,
    pub vendored: Option<bool>,
    pub documentation: Option<bool>,
    pub binary: Option<bool>,
}

#[derive(Clone, Debug)]
struct AttributeRule {
    matcher: GlobMatcher,
    basename_only: bool,
    flags: LinguistFlags,
}

/// Parsed `.gitattributes` matcher supporting `linguist-generated`, `linguist-vendored`,
/// `linguist-documentation`, and `binary` attributes.
#[derive(Clone, Debug, Default)]
pub struct GitAttributes {
    rules: Vec<AttributeRule>,
}

impl GitAttributes {
    /// Loads `.gitattributes` from `workdir` and `.git/info/attributes` from `git_dir` if present.
    pub fn load(workdir: &Path, git_dir: &Path) -> Self {
        let root_attrs = std::fs::read_to_string(workdir.join(".gitattributes")).ok();
        Self::with_root(root_attrs.as_deref(), git_dir)
    }

    /// The rules of a root `.gitattributes` given as text (from a commit's tree, for a review
    /// that does not read the working tree), plus `.git/info/attributes` from `git_dir`.
    pub fn with_root(root_attrs: Option<&str>, git_dir: &Path) -> Self {
        let mut combined = String::new();
        if let Some(root_attrs) = root_attrs {
            combined.push_str(root_attrs);
            combined.push('\n');
        }
        if let Ok(info_attrs) = std::fs::read_to_string(git_dir.join("info").join("attributes")) {
            combined.push_str(&info_attrs);
            combined.push('\n');
        }
        Self::parse(&combined)
    }

    /// Parses raw `.gitattributes` text. Later matching rules override earlier ones (Git semantics).
    pub fn parse(content: &str) -> Self {
        let mut rules = Vec::new();
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut tokens = line.split_whitespace();
            let Some(pattern) = tokens.next() else {
                continue;
            };
            let mut flags = LinguistFlags::default();
            let mut any_flag = false;

            for attr in tokens {
                let (name, value) = if let Some(rest) = attr.strip_prefix('-') {
                    (rest, Some(false))
                } else if let Some(rest) = attr.strip_prefix('!') {
                    (rest, None)
                } else if let Some((k, v)) = attr.split_once('=') {
                    let parsed = match v.to_ascii_lowercase().as_str() {
                        "true" | "1" | "yes" => Some(true),
                        "false" | "0" | "no" => Some(false),
                        _ => Some(true),
                    };
                    (k, parsed)
                } else {
                    (attr, Some(true))
                };

                match name {
                    "linguist-generated" => {
                        flags.generated = value;
                        any_flag = true;
                    }
                    "linguist-vendored" => {
                        flags.vendored = value;
                        any_flag = true;
                    }
                    "linguist-documentation" => {
                        flags.documentation = value;
                        any_flag = true;
                    }
                    "binary" => {
                        flags.binary = value;
                        any_flag = true;
                    }
                    _ => {}
                }
            }

            if !any_flag {
                continue;
            }

            let trimmed = pattern.trim_start_matches('/');
            let basename_only = !trimmed.contains('/');
            if let Ok(glob) = Glob::new(trimmed) {
                rules.push(AttributeRule {
                    matcher: glob.compile_matcher(),
                    basename_only,
                    flags,
                });
            }
        }
        Self { rules }
    }

    /// Evaluates effective linguist/binary attributes for a repo-relative path.
    pub fn evaluate(&self, path: &str) -> LinguistFlags {
        let normalized = path.replace('\\', "/");
        let file_name = Path::new(&normalized)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&normalized);

        let mut out = LinguistFlags::default();
        for rule in &self.rules {
            let matched = if rule.basename_only {
                rule.matcher.is_match(file_name) || rule.matcher.is_match(&normalized)
            } else {
                rule.matcher.is_match(&normalized)
            };
            if matched {
                if let Some(v) = rule.flags.generated {
                    out.generated = Some(v);
                }
                if let Some(v) = rule.flags.vendored {
                    out.vendored = Some(v);
                }
                if let Some(v) = rule.flags.documentation {
                    out.documentation = Some(v);
                }
                if let Some(v) = rule.flags.binary {
                    out.binary = Some(v);
                }
            }
        }
        out
    }
}

/// Classifies one row of the change list.
///
/// A submodule pointer is a dependency moving to another commit, so it goes with the build
/// files whatever `.gitattributes` says about the path: a `linguist-vendored` rule on the
/// directory would otherwise put it in the bucket that starts collapsed. A file row is
/// classified by [`classify_path`], also when it shares its path with a submodule.
pub fn classify_change(stat: &FileChangeStat, attrs: &GitAttributes) -> TriageBucket {
    if stat.is_submodule() {
        return TriageBucket::ConfigAndBuild;
    }
    classify_path(&stat.path, stat.is_binary, attrs)
}

/// Classifies a repo-relative file path into its base `TriageBucket` (excluding dynamic
/// `StaleOrFlagged` elevation, which is applied at view/session time).
pub fn classify_path(path: &str, is_binary: bool, attrs: &GitAttributes) -> TriageBucket {
    let normalized = path.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    let file_name = Path::new(&normalized)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&normalized);
    let file_name_lower = file_name.to_ascii_lowercase();
    let ext = Path::new(file_name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());

    let flags = attrs.evaluate(&normalized);

    // 1. Explicit `.gitattributes` linguist rules take top precedence.
    if flags.generated == Some(true) || flags.vendored == Some(true) || flags.binary == Some(true) {
        return TriageBucket::GeneratedOrBinary;
    }
    if flags.documentation == Some(true) {
        return TriageBucket::Docs;
    }

    // 2. Binary content or built-in generated/lockfile patterns (unless explicitly negated).
    let allow_generated_heuristic = generated_patterns_allowed(flags);
    if is_binary
        || (allow_generated_heuristic && is_generated_or_lockfile(&lower, &file_name_lower))
    {
        return TriageBucket::GeneratedOrBinary;
    }

    // 3. Documentation files.
    if flags.documentation != Some(false) && is_docs(&lower, &file_name_lower, ext.as_deref()) {
        return TriageBucket::Docs;
    }

    // 4. Config & build files.
    if is_config_or_build(&lower, &file_name_lower, ext.as_deref()) {
        return TriageBucket::ConfigAndBuild;
    }

    // 5. Tests & benchmarks.
    if is_test_path(&lower, &file_name_lower) {
        return TriageBucket::Tests;
    }

    // 6. Default: Source code.
    TriageBucket::Source
}

/// Whether `path` is generated by a tool or is a lockfile, by the same rules
/// [`classify_path`] uses, with `.gitattributes` `linguist-generated` taking precedence (a
/// `-linguist-generated` rule switches the built-in patterns off for that path).
///
/// A binary file is not generated by this definition: an image is not a build artifact.
pub fn is_generated_path(path: &str, attrs: &GitAttributes) -> bool {
    let normalized = path.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    let file_name_lower = Path::new(&normalized)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&normalized)
        .to_ascii_lowercase();
    let flags = attrs.evaluate(&normalized);
    flags.generated == Some(true)
        || (generated_patterns_allowed(flags) && is_generated_or_lockfile(&lower, &file_name_lower))
}

/// Whether the built-in generated and vendored patterns apply, or a `-linguist-generated` /
/// `-linguist-vendored` rule switched them off for the path. One rule for
/// [`classify_path`] and the file tree's filters, so the tree never hides a file triage calls
/// source.
fn generated_patterns_allowed(flags: LinguistFlags) -> bool {
    flags.generated != Some(false) && flags.vendored != Some(false)
}

/// Whether `path` is third-party code: `.gitattributes` says so, or it lies in one of the
/// folders vendored code lives in (`vendor/`, `third_party/`, `node_modules/`, `dist/`).
pub fn is_vendored_path(path: &str, attrs: &GitAttributes) -> bool {
    let normalized = path.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    let flags = attrs.evaluate(&normalized);
    flags.vendored == Some(true)
        || (generated_patterns_allowed(flags)
            && lower.split('/').any(|segment| {
                matches!(
                    segment,
                    "vendor" | "third_party" | "third-party" | "node_modules" | "dist"
                )
            }))
}

fn is_generated_or_lockfile(lower_path: &str, file_name_lower: &str) -> bool {
    const LOCKFILES: &[&str] = &[
        "cargo.lock",
        "package-lock.json",
        "pnpm-lock.yaml",
        "yarn.lock",
        "bun.lock",
        "bun.lockb",
        "uv.lock",
        "poetry.lock",
        "pipfile.lock",
        "gemfile.lock",
        "go.sum",
        "flake.lock",
        "composer.lock",
        "podfile.lock",
        "mix.lock",
        "gradle.lockfile",
        "shrinkwrap.json",
    ];
    if LOCKFILES.contains(&file_name_lower) {
        return true;
    }

    if file_name_lower.ends_with(".min.js")
        || file_name_lower.ends_with(".min.css")
        || file_name_lower.ends_with(".js.map")
        || file_name_lower.ends_with(".css.map")
        || file_name_lower.ends_with(".pb.go")
        || file_name_lower.ends_with(".pb.rs")
        || file_name_lower.ends_with(".g.dart")
        || file_name_lower.ends_with(".designer.cs")
        || file_name_lower.contains(".generated.")
        || file_name_lower.contains("_generated.")
        || file_name_lower.ends_with(".snap")
    {
        return true;
    }

    let segments: Vec<&str> = lower_path.split('/').collect();
    segments.iter().any(|seg| {
        matches!(
            *seg,
            "vendor" | "third_party" | "node_modules" | "dist" | "generated" | "__snapshots__"
        )
    })
}

fn is_docs(lower_path: &str, file_name_lower: &str, ext: Option<&str>) -> bool {
    if matches!(ext, Some("md" | "mdx" | "rst" | "adoc" | "txt" | "org")) {
        return true;
    }
    if file_name_lower.starts_with("license")
        || file_name_lower.starts_with("notice")
        || file_name_lower.starts_with("changelog")
        || file_name_lower.starts_with("readme")
        || file_name_lower.starts_with("authors")
    {
        return true;
    }
    lower_path.starts_with("docs/") || lower_path.contains("/docs/")
}

fn is_config_or_build(lower_path: &str, file_name_lower: &str, ext: Option<&str>) -> bool {
    if lower_path.starts_with(".github/")
        || lower_path.starts_with(".gitlab/")
        || lower_path.starts_with(".circleci/")
        || lower_path.starts_with(".vscode/")
    {
        return true;
    }

    if matches!(
        file_name_lower,
        "cargo.toml"
            | "package.json"
            | "pyproject.toml"
            | "setup.cfg"
            | "go.mod"
            | "gemfile"
            | "makefile"
            | "justfile"
            | "cmakelists.txt"
            | "build.bazel"
            | "workspace"
            | "flake.nix"
            | "shell.nix"
            | "default.nix"
            | ".gitignore"
            | ".gitattributes"
            | ".editorconfig"
            | ".dockerignore"
            | ".prettierrc"
            | ".eslintrc"
            | "rust-toolchain.toml"
            | "clippy.toml"
            | "rustfmt.toml"
            | "deny.toml"
    ) || file_name_lower.starts_with("dockerfile")
        || file_name_lower.starts_with("docker-compose")
        || file_name_lower.starts_with("tsconfig")
    {
        return true;
    }

    matches!(
        ext,
        Some("toml" | "yaml" | "yml" | "json" | "jsonc" | "ini" | "cfg" | "cmake" | "nix" | "mk")
    )
}

fn is_test_path(lower_path: &str, file_name_lower: &str) -> bool {
    let segments: Vec<&str> = lower_path.split('/').collect();
    if segments.iter().any(|seg| {
        matches!(
            *seg,
            "tests" | "test" | "__tests__" | "spec" | "specs" | "benches" | "fixtures" | "e2e"
        )
    }) {
        return true;
    }

    let stem = Path::new(file_name_lower)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name_lower);

    stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem.ends_with(".test")
        || stem.ends_with(".spec")
        || stem.starts_with("test_")
        || stem == "tests"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_builtin_buckets() {
        let attrs = GitAttributes::default();
        assert_eq!(
            classify_path("src/main.rs", false, &attrs),
            TriageBucket::Source
        );
        assert_eq!(
            classify_path("crates/core/tests/diff_test.rs", false, &attrs),
            TriageBucket::Tests
        );
        assert_eq!(
            classify_path("src/billing/vat.spec.ts", false, &attrs),
            TriageBucket::Tests
        );
        assert_eq!(
            classify_path("Cargo.toml", false, &attrs),
            TriageBucket::ConfigAndBuild
        );
        assert_eq!(
            classify_path(".github/workflows/ci.yml", false, &attrs),
            TriageBucket::ConfigAndBuild
        );
        assert_eq!(
            classify_path("docs/features.md", false, &attrs),
            TriageBucket::Docs
        );
        assert_eq!(
            classify_path("Cargo.lock", false, &attrs),
            TriageBucket::GeneratedOrBinary
        );
        assert_eq!(
            classify_path("assets/logo.png", true, &attrs),
            TriageBucket::GeneratedOrBinary
        );
    }

    #[test]
    fn gitattributes_linguist_overrides_heuristics() {
        let attrs = GitAttributes::parse(
            r#"
src/schema/*.rs linguist-generated=true
vendor/special.rs -linguist-generated
notes/spec.rs linguist-documentation
"#,
        );
        assert_eq!(
            classify_path("src/schema/v1.rs", false, &attrs),
            TriageBucket::GeneratedOrBinary
        );
        assert_eq!(
            classify_path("vendor/special.rs", false, &attrs),
            TriageBucket::Source
        );
        assert_eq!(
            classify_path("notes/spec.rs", false, &attrs),
            TriageBucket::Docs
        );
    }
}

#[cfg(test)]
mod tree_filter_tests {
    use super::*;

    #[test]
    fn a_negated_linguist_rule_switches_the_tree_filters_off_with_triage() {
        // `-linguist-vendored`: neither the vendored folder nor the generated patterns apply,
        // so triage calls the file source and the tree does not hide it.
        let attrs = GitAttributes::parse("vendor/** -linguist-vendored\n");
        assert_eq!(
            classify_path("vendor/x.rs", false, &attrs),
            TriageBucket::Source
        );
        assert!(!is_vendored_path("vendor/x.rs", &attrs));
        assert!(!is_generated_path("vendor/x.rs", &attrs));

        // `-linguist-generated` switches the same built-in patterns off.
        let attrs = GitAttributes::parse("vendor/** -linguist-generated\n");
        assert_eq!(
            classify_path("vendor/x.rs", false, &attrs),
            TriageBucket::Source
        );
        assert!(!is_vendored_path("vendor/x.rs", &attrs));
        assert!(!is_generated_path("vendor/x.rs", &attrs));

        // Without a rule, the folder is vendored and generated, as triage has it.
        let attrs = GitAttributes::default();
        assert_eq!(
            classify_path("vendor/x.rs", false, &attrs),
            TriageBucket::GeneratedOrBinary
        );
        assert!(is_vendored_path("vendor/x.rs", &attrs));
        assert!(is_generated_path("vendor/x.rs", &attrs));

        // `linguist-generated` marks it generated without making it vendored.
        let attrs = GitAttributes::parse("src/gen/* linguist-generated\n");
        assert!(is_generated_path("src/gen/x.rs", &attrs));
        assert!(!is_vendored_path("src/gen/x.rs", &attrs));
    }
}
