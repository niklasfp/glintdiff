//! What the desktop app's window remembers of its panes from one start to the next: whether the
//! Outline is shown below the files and how high it is, and whether the strip of open work shows
//! names beside its icons.
//!
//! It is state and not a setting, so it is kept beside the recently opened repositories, in the
//! file [`crate::config_paths::ConfigPaths::window_layout_file`] names, and never in
//! `config.toml`. Nothing depends on it: a file that is missing, damaged or of another version
//! is the layout a window starts with, and of two windows the one that changed last is kept.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::recent::write_owner_only;

const FILE_VERSION: u32 = 1;
/// More than the file ever has.
const MAX_FILE_BYTES: u64 = 16 * 1024;
/// Higher than any window: a number past it was not written by a drag.
const MAX_HEIGHT: f32 = 20_000.0;

/// The panes of the window as they were left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowLayout {
    pub outline_shown: bool,
    /// How high the reader made the Outline, in points. `None` while that is left to the app.
    pub outline_height: Option<f32>,
    /// Whether the strip shows names beside its icons, where the window has room for them.
    /// `None` until somebody has chosen.
    pub strip_expanded: Option<bool>,
}

impl Default for WindowLayout {
    fn default() -> Self {
        Self {
            outline_shown: true,
            outline_height: None,
            strip_expanded: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    outline: StoredOutline,
    /// Read as whatever it is: a version that does not know it leaves it out, and one that says
    /// nothing leaves the rest. It is there once somebody has chosen.
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    strip: serde_json::Value,
}

#[derive(Serialize, Deserialize)]
struct StoredOutline {
    shown: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    height: Option<f32>,
}

impl WindowLayout {
    /// Reads the layout from `file`; what cannot be used is as a window starts with it.
    pub fn load(file: &Path) -> Self {
        let usable = std::fs::metadata(file)
            .is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_FILE_BYTES);
        let stored = usable
            .then(|| std::fs::read_to_string(file).ok())
            .flatten()
            .and_then(|text| serde_json::from_str::<Stored>(&text).ok())
            .filter(|stored| stored.version == FILE_VERSION);
        let Some(Stored { outline, strip, .. }) = stored else {
            return Self::default();
        };
        Self {
            outline_shown: outline.shown,
            outline_height: outline.height.filter(|h| *h > 0.0 && *h <= MAX_HEIGHT),
            strip_expanded: strip["expanded"].as_bool(),
        }
    }

    /// Writes the layout to `file`, whole or not at all.
    pub fn save(&self, file: &Path) -> Result<()> {
        let stored = Stored {
            version: FILE_VERSION,
            outline: StoredOutline {
                shown: self.outline_shown,
                height: self.outline_height,
            },
            strip: match self.strip_expanded {
                Some(expanded) => serde_json::json!({ "expanded": expanded }),
                None => serde_json::Value::Null,
            },
        };
        let text = serde_json::to_string_pretty(&stored)
            .map_err(|e| CoreError::Io(std::io::Error::other(e)))?;
        write_owner_only(file, &text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layout_is_read_back_as_it_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state").join("window.json");
        assert_eq!(WindowLayout::load(&file), WindowLayout::default());
        for layout in [
            WindowLayout {
                outline_shown: false,
                outline_height: Some(312.5),
                strip_expanded: Some(true),
            },
            WindowLayout {
                strip_expanded: Some(false),
                ..WindowLayout::default()
            },
            WindowLayout::default(),
        ] {
            layout.save(&file).unwrap();
            assert_eq!(WindowLayout::load(&file), layout);
            // What nobody chose is not in the file.
            let text = std::fs::read_to_string(&file).unwrap();
            assert_eq!(text.contains("strip"), layout.strip_expanded.is_some());
        }
    }

    #[test]
    fn a_file_that_cannot_be_used_is_the_layout_of_a_first_start() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("window.json");
        for text in [
            "",
            "not json",
            "[]",
            r#"{"version":1}"#,
            r#"{"version":2,"outline":{"shown":false}}"#,
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(WindowLayout::load(&file), WindowLayout::default(), "{text}");
        }
        std::fs::write(&file, " ".repeat(MAX_FILE_BYTES as usize + 1)).unwrap();
        assert_eq!(WindowLayout::load(&file), WindowLayout::default());
        // One value that says nothing leaves the other.
        for height in ["-4.0", "0", "1e30"] {
            let text = format!(r#"{{"version":1,"outline":{{"shown":false,"height":{height}}}}}"#);
            std::fs::write(&file, text).unwrap();
            let read = WindowLayout::load(&file);
            assert_eq!((read.outline_shown, read.outline_height), (false, None));
        }
        // The file of a version without the strip, and one that says nothing usable of it.
        for strip in ["", r#","strip":4"#, r#","strip":{"expanded":"yes"}"#] {
            let text = format!(r#"{{"version":1,"outline":{{"shown":false}}{strip}}}"#);
            std::fs::write(&file, text).unwrap();
            let read = WindowLayout::load(&file);
            assert_eq!((read.outline_shown, read.strip_expanded), (false, None));
        }
    }
}
