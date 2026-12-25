//! The About dialog both frontends draw: what GlintDiff is, the open-source projects it stands
//! on, and the build and platform facts a bug report needs.
//!
//! The sentences, the credits and the rows of the diagnostics live here, so the terminal app
//! and the desktop app show the same thing. Each frontend adds the facts only it knows: the
//! renderer on the desktop, the terminal's capabilities in the terminal. Neither writes a
//! sentence of its own.
//!
//! Nothing here reads the environment, the file system or the network: a frontend hands in
//! the theme's label, where the configuration lives and its own rows. The diagnostics Markdown
//! is plain text a reviewer can paste into an issue; paths under the home folder are shortened
//! to `~` first.

use std::path::{MAIN_SEPARATOR, Path};

use crate::{APP_GIT_SHA, APP_VERSION};

/// The app's name, as both frontends draw it above the sentence.
pub const NAME: &str = "GlintDiff";

/// The one sentence under the name.
pub const TAGLINE: &str = "Fast, low-memory review of Git branches.";

/// What the About tab says the app does.
pub const WHAT_IT_DOES: &str = "Mark files and hunks reviewed, leave comments where the code \
     is, and see what changed since you last looked, in the terminal or on the desktop.";

/// The licence line of the About tab.
pub const LICENSE: &str = "MIT License · © 2026 GlintDiff Contributors";

/// The sentence above the credits.
pub const CREDITS_INTRO: &str = "GlintDiff stands on these open-source projects, among others:";

/// The note under the diagnostics.
pub const DIAGNOSTICS_NOTE: &str =
    "Paths under home use ~. Diagnostics stay local; update checks are manual unless auto is on.";

/// What Copy diagnostics says once it has copied the tab.
pub const COPIED: &str = "✓ Copied as Markdown";

/// What the Copy diagnostics button says for a moment after a copy.
pub const COPIED_BUTTON: &str = "✓ Copied";

/// How long a copy confirmation stays on screen, in seconds.
pub const COPIED_SECONDS: f64 = 1.8;

/// One tab of the dialog, in the order they are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AboutTab {
    #[default]
    About,
    Credits,
    Diagnostics,
}

impl AboutTab {
    /// Every tab, left to right.
    pub const ALL: [AboutTab; 3] = [Self::About, Self::Credits, Self::Diagnostics];

    /// The tab's word on its button.
    pub const fn label(self) -> &'static str {
        match self {
            Self::About => "About",
            Self::Credits => "Credits",
            Self::Diagnostics => "Diagnostics",
        }
    }

    /// The tab's place among [`Self::ALL`].
    pub const fn index(self) -> usize {
        match self {
            Self::About => 0,
            Self::Credits => 1,
            Self::Diagnostics => 2,
        }
    }

    /// The tab at `index`, wrapping around.
    pub fn from_index(index: usize) -> Self {
        Self::ALL[index % Self::ALL.len()]
    }

    /// The tab `step` places to the right (or left, for a negative step), wrapping around.
    pub fn step(self, step: isize) -> Self {
        let count = Self::ALL.len() as isize;
        let index = (self.index() as isize + step).rem_euclid(count);
        Self::from_index(index as usize)
    }

    /// The digit `1`, `2` or `3` names this tab, in the terminal.
    pub fn from_digit(digit: char) -> Option<Self> {
        match digit {
            '1' => Some(Self::About),
            '2' => Some(Self::Credits),
            '3' => Some(Self::Diagnostics),
            _ => None,
        }
    }
}

/// One open-source project the app stands on, and what it does here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Credit {
    /// The project's name, as it is written.
    pub name: &'static str,
    /// What the project does in GlintDiff.
    pub what: &'static str,
    /// The licence the version GlintDiff builds declares.
    pub license: &'static str,
}

/// The curated list of the Credits tab.
pub const CREDITS: &[Credit] = &[
    Credit {
        name: "Rune",
        what: "draws the desktop app",
        license: "MIT",
    },
    Credit {
        name: "ratatui",
        what: "draws the terminal app",
        license: "MIT",
    },
    Credit {
        name: "gix",
        what: "reads Git, in pure Rust",
        // `MIT OR Apache-2.0` in the crate's manifest, written short where the credits need
        // the room in a 60-column terminal.
        license: "MIT/Apache-2.0",
    },
    Credit {
        name: "imara-diff",
        what: "computes every diff",
        license: "Apache-2.0",
    },
    Credit {
        name: "tree-sitter",
        what: "symbols and highlighting",
        license: "MIT",
    },
    Credit {
        name: "SQLite",
        what: "remembers your reviews",
        license: "Public domain",
    },
    Credit {
        name: "pulldown-cmark",
        what: "reads Markdown",
        license: "MIT",
    },
    Credit {
        name: "notify",
        what: "notices changes on disk",
        license: "CC0-1.0",
    },
];

/// One line of the Diagnostics tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagnosticRow {
    pub label: &'static str,
    pub value: String,
}

impl DiagnosticRow {
    pub fn new(label: &'static str, value: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
        }
    }
}

/// The rows of the Diagnostics tab: the build, the system and the given frontend's own rows,
/// then the theme and where the configuration lives.
///
/// `config_path` is not shortened yet: [`diagnostics`] puts the home folder down as `~`.
pub fn diagnostics(
    theme: &str,
    config_path: Option<&Path>,
    home: Option<&Path>,
    frontend: &[DiagnosticRow],
) -> Vec<DiagnosticRow> {
    let mut rows = vec![
        DiagnosticRow::new("Version", APP_VERSION),
        DiagnosticRow::new("Commit", APP_GIT_SHA),
        DiagnosticRow::new(
            "System",
            format!("{} · {}", std::env::consts::OS, std::env::consts::ARCH),
        ),
    ];
    rows.extend(frontend.iter().cloned());
    rows.push(DiagnosticRow::new("Theme", theme));
    rows.push(DiagnosticRow::new(
        "Config",
        config_label(config_path, home),
    ));
    rows
}

/// The configuration path as the diagnostics show it: shortened at the home folder, or the
/// sentence for a start with no configuration folder.
pub fn config_label(path: Option<&Path>, home: Option<&Path>) -> String {
    match path {
        Some(path) => shorten_home(path, home),
        None => "no configuration folder".to_string(),
    }
}

/// `path` with the home folder put down as `~`, as these diagnostics show a path. A path that
/// is not under an absolute `home` is shown as it is; the home folder itself is not shortened.
pub fn shorten_home(path: &Path, home: Option<&Path>) -> String {
    let Some(home) = home.filter(|home| is_absolute(home)) else {
        return path.display().to_string();
    };
    match path.strip_prefix(home) {
        Ok(rest) if !rest.as_os_str().is_empty() => {
            format!("~{MAIN_SEPARATOR}{}", rest.display())
        }
        _ => path.display().to_string(),
    }
}

fn is_absolute(path: &Path) -> bool {
    // `Path::is_absolute` treats a Windows path with a drive letter as absolute on Windows
    // only, which is what the diagnostics want: a path is shortened on the platform it is
    // shown on.
    path.is_absolute()
}

/// The Diagnostics tab as Markdown, ready to paste into an issue.
pub fn diagnostics_markdown(rows: &[DiagnosticRow]) -> String {
    let mut out = String::from("## GlintDiff diagnostics\n\n");
    for row in rows {
        out.push_str("- **");
        out.push_str(row.label);
        out.push_str(":** ");
        out.push_str(&row.value);
        out.push('\n');
    }
    out
}

/// The version and commit as one line, for the terminal's narrow fallback.
pub fn version_line() -> String {
    format!("{APP_VERSION} · {APP_GIT_SHA}")
}

/// How far the opening motion has come, in seconds.
pub const MOTION_SECONDS: f64 = 1.05;

/// One frame of the opening motion: how much of each bar shows, how far the glint has popped
/// in, and where the shine is on the name (if it is crossing it).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionFrame {
    /// The left bars' widths as a share of their full width, top to bottom.
    pub left: [f32; 4],
    /// The right bars' widths as a share of their full width, top to bottom.
    pub right: [f32; 3],
    /// How far the glint has popped in, 0 to 1.
    pub glint: f32,
    /// Where the shine is on the name, 0 to 1, while it crosses.
    pub shine: Option<f32>,
    /// The motion is over: this is the last frame.
    pub done: bool,
}

/// The frame the opening motion is at `elapsed` seconds after the dialog opened.
///
/// Left bars grow from the left, staggered top to bottom, then the right bars from the gutter,
/// the glint pops in, and one shine crosses the name. The frame at or past
/// [`MOTION_SECONDS`] is the still picture both frontends draw when motion is reduced.
pub fn motion(elapsed: f64) -> MotionFrame {
    let elapsed = elapsed.max(0.0);
    let mut left = [0.0; 4];
    for (index, width) in left.iter_mut().enumerate() {
        *width = grow(elapsed, index as f64 * 0.05, 0.30);
    }
    let mut right = [0.0; 3];
    for (index, width) in right.iter_mut().enumerate() {
        *width = grow(elapsed, 0.10 + index as f64 * 0.06, 0.30);
    }
    let glint = grow(elapsed, 0.55, 0.22);
    let shine = if (0.72..1.0).contains(&elapsed) {
        Some(((elapsed - 0.72) / 0.28).clamp(0.0, 1.0) as f32)
    } else {
        None
    };
    MotionFrame {
        left,
        right,
        glint,
        shine,
        done: elapsed >= MOTION_SECONDS,
    }
}

fn grow(elapsed: f64, start: f64, duration: f64) -> f32 {
    let t = ((elapsed - start) / duration).clamp(0.0, 1.0);
    // A smooth start and end, so a bar does not snap when it begins or lands.
    (t * t * (3.0 - 2.0 * t)) as f32
}

/// The frame a frontend draws when motion is reduced: the last one.
pub fn still_frame() -> MotionFrame {
    motion(MOTION_SECONDS)
}

/// The colour of the icon's shapes, as the light or dark app icon has them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IconColors {
    /// The icon's upper background colour.
    pub background_top: u32,
    /// The icon's lower background colour.
    pub background_bottom: u32,
    /// The thin outline just inside the background.
    pub rim: u32,
    /// Alpha of the rim and the gap, 0 to 255.
    pub rim_alpha: u8,
    /// The vertical gap between the two columns.
    pub gap: u32,
    /// A bar with no change.
    pub neutral: u32,
    /// A bar of removed lines.
    pub removed: u32,
    /// A bar of added lines.
    pub added: u32,
    /// The glint.
    pub glint: u32,
}

/// The icon's colours for a dark theme, from `assets/glintdiff-icon.svg`.
pub const DARK_ICON: IconColors = IconColors {
    background_top: 0x1f1f22,
    background_bottom: 0x151517,
    rim: 0xffffff,
    rim_alpha: 23,
    gap: 0xffffff,
    neutral: 0x3a3a40,
    removed: 0xe5534b,
    added: 0x57ab5a,
    glint: 0xfafafa,
};

/// The icon's colours for a light theme, from `assets/glintdiff-icon-light.svg`.
pub const LIGHT_ICON: IconColors = IconColors {
    background_top: 0xf4efe5,
    background_bottom: 0xe9e2d4,
    rim: 0x000000,
    rim_alpha: 20,
    gap: 0x000000,
    neutral: 0xcfc6b6,
    removed: 0xc4472f,
    added: 0x2e7a58,
    glint: 0x1a1917,
};

/// The icon's colours for a theme that is dark or light.
pub const fn icon_colors(dark: bool) -> IconColors {
    if dark { DARK_ICON } else { LIGHT_ICON }
}

/// The colour of each left bar, top to bottom, as a dark icon has it.
pub const LEFT_BAR_COLORS: [BarColor; 4] = [
    BarColor::Neutral,
    BarColor::Removed,
    BarColor::Removed,
    BarColor::Neutral,
];

/// The colour of each right bar, top to bottom: the top row has no bar.
pub const RIGHT_BAR_COLORS: [BarColor; 3] = [BarColor::Added, BarColor::Added, BarColor::Neutral];

/// Which colour of an [`IconColors`] a bar draws in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarColor {
    Neutral,
    Removed,
    Added,
}

impl BarColor {
    /// The `0xRRGGBB` colour of this bar in `colors`.
    pub const fn rgb(self, colors: IconColors) -> u32 {
        match self {
            Self::Neutral => colors.neutral,
            Self::Removed => colors.removed,
            Self::Added => colors.added,
        }
    }
}

/// The side of the icon's square, in the units of its SVG.
pub const ICON_VIEW: f32 = 1024.0;

/// A bar of the icon as its SVG draws it: where it starts, how wide it is when it is whole,
/// and its colour. Every bar is [`BAR_HEIGHT`] tall with fully rounded ends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IconBar {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub color: BarColor,
}

/// The height of every bar, in SVG units.
pub const BAR_HEIGHT: f32 = 64.0;

/// The left bars, top to bottom, as `assets/glintdiff-icon.svg` draws them.
pub const LEFT_BARS: [IconBar; 4] = [
    IconBar {
        x: 190.0,
        y: 396.0,
        width: 250.0,
        color: BarColor::Neutral,
    },
    IconBar {
        x: 190.0,
        y: 502.0,
        width: 304.0,
        color: BarColor::Removed,
    },
    IconBar {
        x: 190.0,
        y: 608.0,
        width: 210.0,
        color: BarColor::Removed,
    },
    IconBar {
        x: 190.0,
        y: 714.0,
        width: 270.0,
        color: BarColor::Neutral,
    },
];

/// The right bars, top to bottom; the top row has none.
pub const RIGHT_BARS: [IconBar; 3] = [
    IconBar {
        x: 542.0,
        y: 502.0,
        width: 292.0,
        color: BarColor::Added,
    },
    IconBar {
        x: 542.0,
        y: 608.0,
        width: 230.0,
        color: BarColor::Added,
    },
    IconBar {
        x: 542.0,
        y: 714.0,
        width: 180.0,
        color: BarColor::Neutral,
    },
];

/// The centre of the big glint, in SVG units: the point it grows from.
pub const GLINT_CENTRE: (f32, f32) = (690.0, 312.0);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bars_are_where_both_icon_files_draw_them() {
        for svg in [
            include_str!("../../../assets/glintdiff-icon.svg"),
            include_str!("../../../assets/glintdiff-icon-light.svg"),
        ] {
            for bar in LEFT_BARS.iter().chain(RIGHT_BARS.iter()) {
                let rect = format!(
                    "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\"",
                    bar.x,
                    bar.y,
                    bar.width,
                    BAR_HEIGHT,
                    BAR_HEIGHT / 2.0
                );
                assert!(svg.contains(&rect), "{rect} is not in the icon");
            }
            // The bars are the only rects of that height.
            assert_eq!(
                svg.matches(&format!("height=\"{BAR_HEIGHT}\"")).count(),
                LEFT_BARS.len() + RIGHT_BARS.len()
            );
            assert!(svg.contains(&format!("M{} 142", GLINT_CENTRE.0)));
        }
        assert_eq!(LEFT_BARS.map(|bar| bar.color), LEFT_BAR_COLORS);
        assert_eq!(RIGHT_BARS.map(|bar| bar.color), RIGHT_BAR_COLORS);
    }

    #[test]
    fn the_tabs_wrap_in_both_directions() {
        assert_eq!(AboutTab::from_index(0), AboutTab::About);
        assert_eq!(AboutTab::from_index(3), AboutTab::About);
        assert_eq!(AboutTab::Diagnostics.step(1), AboutTab::About);
        assert_eq!(AboutTab::About.step(-1), AboutTab::Diagnostics);
        assert_eq!(AboutTab::Credits.step(1), AboutTab::Diagnostics);
        assert_eq!(
            AboutTab::ALL
                .iter()
                .map(|tab| tab.index())
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert_eq!(AboutTab::from_digit('2'), Some(AboutTab::Credits));
        assert_eq!(AboutTab::from_digit('4'), None);
    }

    /// `path` as the system the test runs on writes it: an absolute path of Windows has a drive.
    fn native(path: &str) -> String {
        let drive = if cfg!(windows) && path.starts_with('/') {
            "C:"
        } else {
            ""
        };
        format!(
            "{drive}{}",
            path.replace('/', std::path::MAIN_SEPARATOR_STR)
        )
    }

    #[test]
    fn the_diagnostics_shorten_the_home_folder_and_keep_other_paths() {
        let shorten = |path: &str, home: Option<&str>| {
            let home = home.map(native);
            shorten_home(Path::new(&native(path)), home.as_deref().map(Path::new))
        };
        let home = Some("/Users/ada");
        assert_eq!(
            shorten("/Users/ada/.config/glintdiff/config.toml", home),
            native("~/.config/glintdiff/config.toml")
        );
        // The home folder itself is shown as it is; there is no name to put after `~`.
        assert_eq!(shorten("/Users/ada", home), native("/Users/ada"));
        assert_eq!(
            shorten("/etc/glintdiff.toml", home),
            native("/etc/glintdiff.toml")
        );
        // A relative home is no anchor.
        assert_eq!(
            shorten("Users/ada/file", Some("Users/ada")),
            native("Users/ada/file")
        );
        assert_eq!(shorten("/x/y", None), native("/x/y"));
        let (file, home) = (native("/Users/ada/c.toml"), native("/Users/ada"));
        let home = Some(Path::new(&home));
        assert_eq!(
            config_label(Some(Path::new(&file)), home),
            native("~/c.toml")
        );
        assert_eq!(config_label(None, home), "no configuration folder");
    }

    #[test]
    fn the_diagnostics_rows_keep_their_order_and_the_frontends_own_rows() {
        let rows = diagnostics(
            "Glint Dark",
            Some(Path::new(&native(
                "/Users/ada/.config/glintdiff/config.toml",
            ))),
            Some(Path::new(&native("/Users/ada"))),
            &[DiagnosticRow::new("Renderer", "CPU")],
        );
        let labels: Vec<&str> = rows.iter().map(|row| row.label).collect();
        assert_eq!(
            labels,
            vec!["Version", "Commit", "System", "Renderer", "Theme", "Config"]
        );
        assert_eq!(rows[0].value, APP_VERSION);
        assert_eq!(rows[1].value, APP_GIT_SHA);
        assert_eq!(rows[3].value, "CPU");
        assert_eq!(rows[4].value, "Glint Dark");
        assert_eq!(rows[5].value, native("~/.config/glintdiff/config.toml"));
        assert!(!rows[2].value.is_empty());
        assert!(!rows[2].value.contains('/'));
    }

    #[test]
    fn the_markdown_has_one_bullet_per_row() {
        let rows = vec![
            DiagnosticRow::new("Version", "1.2.3"),
            DiagnosticRow::new("Config", "~/.config/glintdiff/config.toml"),
        ];
        assert_eq!(
            diagnostics_markdown(&rows),
            "## GlintDiff diagnostics\n\n\
             - **Version:** 1.2.3\n\
             - **Config:** ~/.config/glintdiff/config.toml\n"
        );
    }

    #[test]
    fn the_motion_runs_once_and_lands_every_bar() {
        let first = motion(0.0);
        assert_eq!(first.left, [0.0; 4]);
        assert_eq!(first.right, [0.0; 3]);
        assert_eq!(first.glint, 0.0);
        assert_eq!(first.shine, None);
        assert!(!first.done);

        let middle = motion(0.2);
        assert!(middle.left.iter().all(|w| *w >= 0.0 && *w <= 1.0));
        assert!(
            middle.left[0] > middle.left[3],
            "the left bars are staggered"
        );
        assert!(middle.right.iter().all(|w| *w >= 0.0 && *w <= 1.0));
        assert_eq!(middle.shine, None);
        assert!(!middle.done);

        let shining = motion(0.85);
        assert!(shining.shine.is_some());
        assert!(shining.glint > 0.0);

        for elapsed in [0.0, 0.2, 0.5, 0.8, 1.04, 1.05, 9.0] {
            let frame = motion(elapsed);
            assert!(frame.left.iter().all(|w| (0.0..=1.0).contains(w)));
            assert!(frame.right.iter().all(|w| (0.0..=1.0).contains(w)));
            assert!((0.0..=1.0).contains(&frame.glint));
            if frame.done {
                assert_eq!(frame.left, [1.0; 4]);
                assert_eq!(frame.right, [1.0; 3]);
                assert_eq!(frame.glint, 1.0);
                assert_eq!(frame.shine, None);
            }
        }
        assert_eq!(motion(9.0), still_frame());
    }

    #[test]
    fn each_credit_is_a_real_project_with_its_licence() {
        assert_eq!(CREDITS.len(), 8);
        for credit in CREDITS {
            assert!(!credit.name.is_empty());
            assert!(!credit.what.is_empty());
            assert!(!credit.license.is_empty());
        }
        assert_eq!(CREDITS[0].name, "Rune");
        assert_eq!(CREDITS[5].name, "SQLite");
    }
}
