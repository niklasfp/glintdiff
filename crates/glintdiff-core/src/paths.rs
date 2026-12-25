//! Paths as people and other programs write them.
//!
//! Resolving a path on Windows yields one like `\\?\C:\work\repo`. The standard library reads
//! it, but nobody writes a folder so in a list or a message, Git makes no repository there, and
//! an agent that is given it, as the folder of its session or in `PWD`, sends back paths in
//! another form, which are then taken for other files. A resolved path that is shown, stored or
//! handed to a program is therefore made here. Two paths that are only compared, both resolved,
//! need nothing of it.

use std::io;
use std::path::{Component, MAIN_SEPARATOR, Path, PathBuf};

/// The most characters a path of Windows is written plain with. Programs that know only the
/// ordinary limit open no file whose path is longer than 259, SQLite among them, and make no
/// folder with one longer than 247. The path here is mostly a folder that others make files in,
/// `.git\glintdiff.db-journal` and the refs and locks of Git, so it leaves them room.
const LONGEST_PLAIN: usize = 200;

/// `path` with its links resolved, as one writes it by hand.
pub fn resolved(path: &Path) -> io::Result<PathBuf> {
    path.canonicalize().map(plain)
}

/// `path` without the `\\?\` in front, where it names the same file without it and is not too
/// long for other programs then. Any other path, and every path of another system, as it is.
pub fn plain(path: PathBuf) -> PathBuf {
    match path.to_str().filter(|_| cfg!(windows)).and_then(plain_text) {
        Some(text) => PathBuf::from(text),
        None => path,
    }
}

/// `path`, which lies in the working tree or is relative to it, as Git and the lists of files
/// write it: with `/`. A path that starts at a drive or at the root is shown as it is.
pub(crate) fn shown_in_tree(path: &Path) -> String {
    let text = path.display().to_string();
    let from_a_root = path
        .components()
        .any(|part| matches!(part, Component::Prefix(_) | Component::RootDir));
    match cfg!(windows) && !from_a_root {
        true => text.replace(MAIN_SEPARATOR, "/"),
        false => text,
    }
}

/// `path` from the working tree `tree`, where it lies in it, and else as it is.
pub(crate) fn from_tree(tree: &Path, path: &Path) -> PathBuf {
    let written = plain(path.to_path_buf());
    written.strip_prefix(tree).unwrap_or(path).to_path_buf()
}

/// Whether Windows can take `path` for another file than its text says: a part of it has a
/// `:`, which names a stream of the file before it, or is a name Windows changes or takes for a
/// device. The `:` of the drive it starts at does not count. Tells from the text alone, on
/// every system the same.
pub(crate) fn is_ambiguous_on_windows(path: &str) -> bool {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let names = match path.as_bytes() {
        [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic() => &path[2..],
        _ => path,
    };
    names
        .split(['/', '\\'])
        // The folder itself, and the one above it.
        .filter(|name| !matches!(*name, "." | ".."))
        .any(|name| name.contains(':') || !means_itself(name))
}

/// The path of Windows `path` without its `\\?\`, or `None` when it has none or needs it.
fn plain_text(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\?\")?;
    let (start, names) = match rest.strip_prefix(r"UNC\") {
        Some(share) => (r"\\".to_string(), share),
        None => {
            let (drive, names) = rest.split_at_checked(3)?;
            let mut letters = drive.chars();
            let is_drive = letters.next()?.is_ascii_alphabetic() && letters.as_str() == r":\";
            (is_drive.then(|| drive.to_string())?, names)
        }
    };
    let written = format!("{start}{names}");
    (names.split('\\').all(means_itself) && written.encode_utf16().count() <= LONGEST_PLAIN)
        .then_some(written)
}

/// Whether Windows takes the name as it is written: without `\\?\` it leaves out a dot or a
/// space at the end, and takes the name of a device, with any extension, for the device.
fn means_itself(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let stem = stem.to_ascii_uppercase();
    let numbered = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(n, "0" | "¹" | "²" | "³") || matches!(n.as_bytes(), [b'1'..=b'9'])
        });
    let device = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    );
    !name.ends_with(['.', ' ']) && !name.contains('/') && !device && !numbered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_resolved_path_of_windows_is_written_as_by_hand_where_it_means_the_same() {
        for (path, written) in [
            (r"\\?\C:\work\repo", r"C:\work\repo"),
            (r"\\?\d:\", r"d:\"),
            (
                r"\\?\C:\work\.git\con-fig\nul-a.txt",
                r"C:\work\.git\con-fig\nul-a.txt",
            ),
            (r"\\?\UNC\server\share\repo", r"\\server\share\repo"),
            (r"\\?\C:\æøå\COM10", r"C:\æøå\COM10"),
        ] {
            assert_eq!(plain_text(path).as_deref(), Some(written), "{path}");
        }
        for path in [
            r"C:\work\repo",
            "/work/repo",
            r"\\server\share",
            r"\\?\Volume{0f}\repo",
            r"\\?\C:",
            r"\\?\æ:\x",
            r"\\?\C:\work\ends.",
            r"\\?\C:\work\ends \repo",
            r"\\?\C:\work\..\repo",
            r"\\?\C:\work\nul",
            r"\\?\C:\work\Aux.txt\x",
            r"\\?\C:\work\com1",
            r"\\?\C:\a/b",
        ] {
            assert_eq!(plain_text(path), None, "{path}");
        }
    }

    #[test]
    fn a_long_path_of_windows_stays_as_it_is_resolved() {
        let of = |length: usize| format!(r"C:\{}", "ø".repeat(length - 3));
        for (length, is_plain) in [(200, true), (201, false), (300, false)] {
            let path = of(length);
            let written = plain_text(&format!(r"\\?\{path}"));
            assert_eq!(written, is_plain.then_some(path), "{length}");
        }
    }

    /// The database is opened by a program part that knows only the ordinary limit of Windows.
    #[test]
    fn a_database_opens_in_a_folder_far_down() {
        let dir = tempfile::tempdir().unwrap();
        let mut folder = dir.path().canonicalize().unwrap();
        while folder.as_os_str().len() < 245 {
            folder.push("a-folder-far-down");
        }
        std::fs::create_dir_all(&folder).unwrap();
        let file = resolved(&folder).unwrap().join("glintdiff.db");
        crate::store::ReviewStore::open(&file).unwrap();
        assert!(folder.join("glintdiff.db").is_file());
    }

    #[test]
    fn a_path_is_told_from_the_tree_in_either_form() {
        let dir = tempfile::tempdir().unwrap();
        let tree = resolved(dir.path()).unwrap();
        let file: PathBuf = ["src", "a.txt"].iter().collect();
        for given in [
            file.clone(),
            tree.join(&file),
            dir.path().canonicalize().unwrap().join(&file),
        ] {
            assert_eq!(from_tree(&tree, &given), file, "{given:?}");
        }
        let elsewhere = tree.with_file_name("elsewhere").join(&file);
        assert_eq!(from_tree(&tree, &elsewhere), elsewhere);
    }

    #[test]
    fn a_name_windows_takes_for_another_is_known_on_every_system() {
        for path in [
            "mise.toml::$DATA",
            "mise.toml:x",
            "web/lefthook.yml::$DATA",
            r"web\lefthook.yml::$DATA",
            "mise.toml.",
            "mise.toml...",
            "AGENTS.md ",
            "AGENTS.md. .",
            "mise./config.toml",
            "mise /config.toml",
            "folder::$INDEX_ALLOCATION/a.txt",
            "C:mise.toml",
            "src/nul.txt",
            r"C:\work\repo\mise.toml.",
            r"\\?\C:\work\repo\mise.toml:x",
            r"\\server\share\repo\mise.toml ",
        ] {
            assert!(is_ambiguous_on_windows(path), "{path}");
        }
        for path in [
            "src/lib.rs",
            "./src/lib.rs",
            "src//lib.rs",
            "src/",
            "docs/a b.md",
            "a..b/.c",
            "src/æøå.rs",
            "/work/repo/src/lib.rs",
            "C:/work/repo/src/lib.rs",
            r"C:\work\repo\src\lib.rs",
            r"\\?\C:\work\repo\src\lib.rs",
            r"\\?\UNC\server\share\repo\lib.rs",
            r"\\server\share\repo\lib.rs",
        ] {
            assert!(!is_ambiguous_on_windows(path), "{path}");
        }
    }

    #[test]
    fn a_folder_is_resolved_to_a_path_other_programs_take() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("repo");
        std::fs::create_dir(&folder).unwrap();
        let found = resolved(&folder.join("..").join("repo")).unwrap();
        assert_eq!(
            found.canonicalize().unwrap(),
            folder.canonicalize().unwrap()
        );
        assert!(!found.display().to_string().contains('?'), "{found:?}");
        assert!(resolved(&folder.join("gone")).is_err());
    }

    #[test]
    fn a_path_in_the_tree_is_shown_as_git_writes_it() {
        let file: PathBuf = ["src", "ui", "a.txt"].iter().collect();
        assert_eq!(shown_in_tree(&file), "src/ui/a.txt");
        let whole = std::env::temp_dir().join("a.txt");
        assert_eq!(shown_in_tree(&whole), whole.display().to_string());
    }
}
