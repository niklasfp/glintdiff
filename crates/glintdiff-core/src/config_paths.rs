//! Where the user's configuration lives. The one place that builds these paths: the TUI, the
//! GUI, the CLI and everything in this crate ask [`ConfigPaths`], and no caller joins
//! `glintdiff`, `config.toml` or `themes` onto a directory itself.
//!
//! The configuration directory:
//!
//! | Platform | Directory |
//! | --- | --- |
//! | macOS, Linux and other Unix | `$XDG_CONFIG_HOME/glintdiff/` when `XDG_CONFIG_HOME` is an absolute path, else `~/.config/glintdiff/` |
//! | Windows | `%APPDATA%\glintdiff\` |
//!
//! It holds `config.toml` and the custom themes directory `themes/`. `GLINTDIFF_CONFIG`
//! ([`CONFIG_PATH_ENV`]) names another file for `config.toml` on every platform; it does not
//! move the themes directory.
//!
//! **macOS before the move.** GlintDiff used to keep the directory in
//! `~/Library/Application Support/glintdiff/` on macOS, and what a user saved there keeps
//! working:
//!
//! - `config.toml`: while the configuration directory has none and the old directory has one,
//!   the old file is read ([`ConfigPaths::old_file_in_use`]). A save always writes the
//!   configuration directory and never touches the old file, so from the first save on the new
//!   file is the one read. A file in both places means the new one is read and the old one is
//!   ignored.
//! - `themes/`: both directories are read ([`ConfigPaths::theme_dirs`]), and a theme file with
//!   the same name in both is taken from the configuration directory. Themes are never written,
//!   so the old directory stays readable for as long as it exists.
//!
//! Nothing here deletes, moves or writes a file in the old directory.
//!
//! **State.** What the apps remember between runs and the user never edits is not
//! configuration and is not kept with it. The state directory:
//!
//! | Platform | Directory |
//! | --- | --- |
//! | macOS, Linux and other Unix | `$XDG_STATE_HOME/glintdiff/` when `XDG_STATE_HOME` is an absolute path, else `~/.local/state/glintdiff/` |
//! | Windows | `%LOCALAPPDATA%\glintdiff\` |
//!
//! It holds `recent.json`, the repositories opened before ([`ConfigPaths::recent_file`], read
//! and written by [`crate::recent`]), and `crashes/`, the reports of the crash guard
//! ([`ConfigPaths::crash_dir`], written and read by [`crate::crash`]), and
//! `review_queue.json`, the Review Queue's last listings ([`ConfigPaths::review_queue_file`],
//! read and written by [`crate::review_queue::ReviewQueue`]), and `review_queue_snoozed.json`,
//! the pull requests snoozed in it ([`ConfigPaths::review_queue_snooze_file`], read and
//! written by [`crate::review_queue::Snoozes`]). And `code_mode_trust.json`, the worktrees trusted for the
//! assistant's Code Mode ([`ConfigPaths::code_mode_trust_file`], read and written by
//! [`crate::code_mode_trust`]). And `window.json`, how the desktop app's window was left
//! ([`ConfigPaths::window_layout_file`], read and written by [`crate::window_layout`]).
//! `GLINTDIFF_CONFIG` does not move it.
//!
//! [`ConfigPaths::resolve`] reads the process environment and does not touch the file system;
//! what depends on which files exist is asked when it is needed, because a save, or another
//! GlintDiff process, changes the answer. Tests resolve from a [`PathEnv`] they fill in
//! themselves, so they never look at the home directory of whoever runs them.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::config::{AppConfig, CONFIG_PATH_ENV};
use crate::error::Result;

/// The directory GlintDiff's files are in, inside the per-user configuration directory.
const APP_DIR: &str = "glintdiff";

/// The settings file in the configuration directory.
const CONFIG_FILE: &str = "config.toml";

/// The custom themes directory in the configuration directory.
const THEMES_DIR: &str = "themes";

/// The file in the state directory that lists the repositories opened before.
const RECENT_FILE: &str = "recent.json";

/// The directory in the state directory that holds the crash reports.
const CRASH_DIR: &str = "crashes";

/// The file in the state directory that keeps the Review Queue's last listings.
const REVIEW_QUEUE_FILE: &str = "review_queue.json";

/// The file in the state directory that keeps the pull requests the Review Queue snoozed.
const REVIEW_QUEUE_SNOOZE_FILE: &str = "review_queue_snoozed.json";

/// The file the worktrees trusted for Code Mode are kept in, in the state directory.
const CODE_MODE_TRUST_FILE: &str = "code_mode_trust.json";

/// The file in the state directory that keeps how the desktop app's window was left.
const WINDOW_LAYOUT_FILE: &str = "window.json";

/// The file that persists update verification state (monotonic sequence high-water mark), in
/// the state directory.
const UPDATES_STATE_FILE: &str = "updates.json";

/// The directory that holds staged desktop update bundles and updater state, in the state
/// directory.
const UPDATES_DIR: &str = "updates";

/// The environment variable of the XDG Base Directory specification that names the per-user
/// configuration directory. Only an absolute path counts; anything else is ignored.
pub const XDG_CONFIG_HOME_ENV: &str = "XDG_CONFIG_HOME";

/// The environment variable of the XDG Base Directory specification that names the per-user
/// state directory. Only an absolute path counts; anything else is ignored.
pub const XDG_STATE_HOME_ENV: &str = "XDG_STATE_HOME";

/// The platform families that keep their configuration in different places.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Platform {
    /// macOS: the XDG rule, plus the directory GlintDiff used there before.
    MacOs,
    /// Linux and every other Unix: the XDG rule.
    #[default]
    Unix,
    /// Everything else, which is Windows: the system's per-user configuration directory.
    Other,
}

impl Platform {
    /// The platform this build runs on.
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(unix) {
            Self::Unix
        } else {
            Self::Other
        }
    }
}

/// Everything the configuration paths are resolved from. [`PathEnv::from_process`] fills it
/// from the running process; a test fills it in by hand.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathEnv {
    pub platform: Platform,
    /// The user's home directory.
    pub home: Option<PathBuf>,
    /// The value of `GLINTDIFF_CONFIG`.
    pub explicit_file: Option<OsString>,
    /// The value of `XDG_CONFIG_HOME`. Read on [`Platform::MacOs`] and [`Platform::Unix`].
    pub xdg_config_home: Option<OsString>,
    /// The system's per-user configuration directory. Read on [`Platform::Other`] only, where
    /// it is the roaming application data directory of Windows.
    pub system_config_dir: Option<PathBuf>,
    /// The value of `XDG_STATE_HOME`. Read on [`Platform::MacOs`] and [`Platform::Unix`].
    pub xdg_state_home: Option<OsString>,
    /// The system's per-user directory for data that stays on this machine. Read on
    /// [`Platform::Other`] only, where it is the local application data directory of Windows.
    pub system_state_dir: Option<PathBuf>,
}

impl PathEnv {
    /// The environment of the running process.
    pub fn from_process() -> Self {
        let platform = Platform::current();
        Self {
            platform,
            home: dirs::home_dir(),
            explicit_file: std::env::var_os(CONFIG_PATH_ENV),
            xdg_config_home: std::env::var_os(XDG_CONFIG_HOME_ENV),
            system_config_dir: match platform {
                Platform::Other => dirs::config_dir(),
                Platform::MacOs | Platform::Unix => None,
            },
            xdg_state_home: std::env::var_os(XDG_STATE_HOME_ENV),
            system_state_dir: match platform {
                Platform::Other => dirs::data_local_dir(),
                Platform::MacOs | Platform::Unix => None,
            },
        }
    }
}

/// The paths of the user's configuration. See the module documentation for the rules.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigPaths {
    platform: Platform,
    home: Option<PathBuf>,
    file: Option<PathBuf>,
    old_file: Option<PathBuf>,
    themes_dir: Option<PathBuf>,
    old_themes_dir: Option<PathBuf>,
    recent_file: Option<PathBuf>,
    crash_dir: Option<PathBuf>,
    review_queue_file: Option<PathBuf>,
    review_queue_snooze_file: Option<PathBuf>,
    code_mode_trust_file: Option<PathBuf>,
    window_layout_file: Option<PathBuf>,
    updates_state_file: Option<PathBuf>,
    updates_dir: Option<PathBuf>,
}

impl ConfigPaths {
    /// The paths for the running process. Reads the environment; does not touch the file
    /// system.
    pub fn resolve() -> Self {
        Self::from_env(&PathEnv::from_process())
    }

    /// The paths for `env`. A pure function of its argument.
    pub fn from_env(env: &PathEnv) -> Self {
        let dir = config_base_dir(env).map(|base| base.join(APP_DIR));
        // Where GlintDiff kept the directory on macOS before. There is none when it would be
        // the configuration directory itself (`XDG_CONFIG_HOME` pointed at it).
        let old_dir = match env.platform {
            Platform::MacOs => env
                .home
                .as_ref()
                .map(|home| {
                    home.join("Library")
                        .join("Application Support")
                        .join(APP_DIR)
                })
                .filter(|old| dir.as_ref() != Some(old)),
            Platform::Unix | Platform::Other => None,
        };
        let explicit = env
            .explicit_file
            .as_ref()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        // A file the user named is the whole answer: no other file is read in its place.
        let (file, old_file) = match explicit {
            Some(explicit) => (Some(explicit), None),
            None => (
                dir.as_ref().map(|dir| dir.join(CONFIG_FILE)),
                old_dir.as_ref().map(|old| old.join(CONFIG_FILE)),
            ),
        };
        Self {
            platform: env.platform,
            home: env.home.clone(),
            file,
            old_file,
            themes_dir: dir.as_ref().map(|dir| dir.join(THEMES_DIR)),
            old_themes_dir: old_dir.as_ref().map(|old| old.join(THEMES_DIR)),
            recent_file: state_base_dir(env).map(|base| base.join(APP_DIR).join(RECENT_FILE)),
            crash_dir: state_base_dir(env).map(|base| base.join(APP_DIR).join(CRASH_DIR)),
            review_queue_file: state_base_dir(env)
                .map(|base| base.join(APP_DIR).join(REVIEW_QUEUE_FILE)),
            review_queue_snooze_file: state_base_dir(env)
                .map(|base| base.join(APP_DIR).join(REVIEW_QUEUE_SNOOZE_FILE)),
            code_mode_trust_file: state_base_dir(env)
                .map(|base| base.join(APP_DIR).join(CODE_MODE_TRUST_FILE)),
            window_layout_file: state_base_dir(env)
                .map(|base| base.join(APP_DIR).join(WINDOW_LAYOUT_FILE)),
            updates_state_file: state_base_dir(env)
                .map(|base| base.join(APP_DIR).join(UPDATES_STATE_FILE)),
            updates_dir: state_base_dir(env).map(|base| base.join(APP_DIR).join(UPDATES_DIR)),
        }
    }

    /// The paths of a configuration kept in one file the caller names, with no themes
    /// directory: for a caller that was handed a file instead of an environment (the desktop
    /// app's tests save through one).
    pub fn for_file(file: impl Into<PathBuf>) -> Self {
        Self {
            file: Some(file.into()),
            ..Self::default()
        }
    }

    /// The file settings are saved to, and read from unless [`Self::old_file_in_use`] says
    /// otherwise. `None` when the platform has no configuration directory to give (no home
    /// directory) and `GLINTDIFF_CONFIG` is not set.
    pub fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    /// The custom themes directory. `None` when the platform has no configuration directory
    /// to give (no home directory).
    pub fn themes_dir(&self) -> Option<&Path> {
        self.themes_dir.as_deref()
    }

    /// The file that lists the repositories opened before, in the state directory. `None` when
    /// the platform has no state directory to give (no home directory), and in paths built
    /// from one file ([`Self::for_file`]) or from nothing: then no list is read or kept.
    pub fn recent_file(&self) -> Option<&Path> {
        self.recent_file.as_deref()
    }

    /// The directory the crash reports are kept in, in the state directory. `None` exactly when
    /// [`Self::recent_file`] is: then no report is written or looked for.
    pub fn crash_dir(&self) -> Option<&Path> {
        self.crash_dir.as_deref()
    }

    /// The file the Review Queue keeps its last listings in, in the state directory, so
    /// Home can show them before anything is fetched ([`crate::review_queue::ReviewQueue`]).
    /// `None` exactly when [`Self::recent_file`] is: then no listing is kept.
    pub fn review_queue_file(&self) -> Option<&Path> {
        self.review_queue_file.as_deref()
    }

    /// The file the Review Queue keeps its snoozed pull requests in, in the state directory
    /// next to [`Self::review_queue_file`] ([`crate::review_queue::Snoozes`]). Local only:
    /// nothing in it is sent to a host. `None` exactly when [`Self::recent_file`] is: then
    /// nothing is kept snoozed between runs.
    pub fn review_queue_snooze_file(&self) -> Option<&Path> {
        self.review_queue_snooze_file.as_deref()
    }

    /// The file the worktrees the reviewer trusted for the assistant's Code Mode are kept in, in
    /// the state directory next to [`Self::recent_file`] ([`crate::code_mode_trust::CodeModeTrust`]).
    /// Never inside a repository: a branch cannot trust itself. `None` exactly when
    /// [`Self::recent_file`] is: then no worktree is trusted and Code Mode is not offered.
    pub fn code_mode_trust_file(&self) -> Option<&Path> {
        self.code_mode_trust_file.as_deref()
    }

    /// The file that keeps how the desktop app's window was left, in the state directory next
    /// to [`Self::recent_file`] ([`crate::window_layout::WindowLayout`]). `None` exactly when
    /// [`Self::recent_file`] is: then every start is as the first.
    pub fn window_layout_file(&self) -> Option<&Path> {
        self.window_layout_file.as_deref()
    }

    /// The file that persists update verification state (monotonic release sequence high-water
    /// mark), in the state directory next to [`Self::recent_file`]. `None` exactly when
    /// [`Self::recent_file`] is.
    pub fn updates_state_file(&self) -> Option<&Path> {
        self.updates_state_file.as_deref()
    }

    /// The directory where staged desktop update payloads and updater receipts live, in the
    /// state directory. `None` exactly when [`Self::recent_file`] is.
    pub fn updates_dir(&self) -> Option<&Path> {
        self.updates_dir.as_deref()
    }

    /// The old macOS `config.toml`, when it is the file being read: the configuration directory
    /// has no `config.toml` and the old directory has one. Looks at the file system, so the
    /// answer changes with the first save.
    ///
    /// A new file that cannot be reached at all (its directory cannot be created or entered)
    /// is not there: the old file stays in effect until a save has really written the new one.
    pub fn old_file_in_use(&self) -> Option<&Path> {
        let old = self.old_file.as_deref()?;
        let file = self.file.as_deref()?;
        (!file.exists() && old.is_file()).then_some(old)
    }

    /// The file to read the settings from now: [`Self::file`], or the old macOS file while it
    /// is the only one. Looks at the file system.
    pub fn read_file(&self) -> Option<&Path> {
        self.old_file_in_use().or(self.file())
    }

    /// The directories custom themes are loaded from, in loading order: a theme file in a later
    /// directory replaces one of the same name from an earlier one. The old macOS directory
    /// comes first, then [`Self::themes_dir`]. A directory that does not exist is listed too;
    /// the loader skips it.
    pub fn theme_dirs(&self) -> Vec<PathBuf> {
        self.old_themes_dir
            .iter()
            .chain(self.themes_dir.iter())
            .cloned()
            .collect()
    }

    /// The status line for a start that reads the old macOS file: where the settings are kept
    /// now, where they came from and what a save does. The two paths come first, because a
    /// status line cuts off what does not fit. `None` when the file read is the one
    /// in the configuration directory. Looks at the file system.
    ///
    /// A frontend shows it once per start. It stops by itself with the first save, which
    /// writes the new file (see [`SavedConfig::message`]).
    pub fn moved_notice(&self) -> Option<String> {
        let old = self.old_file_in_use()?;
        let new = self.file()?;
        Some(format!(
            "Settings now live in {}; they are read from {} until you change a setting \
             (the old file is kept).",
            self.display(new),
            self.display(old),
        ))
    }

    /// The user's home directory this start resolved, when it has one. The diagnostics need it
    /// to show a path under it with `~`.
    pub fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    /// `path` as shown to the user: with `~` for the home directory on macOS and Unix, where
    /// that is how such a path is written; as it is everywhere else.
    pub fn display(&self, path: &Path) -> String {
        let under_home = match self.platform {
            Platform::MacOs | Platform::Unix => self
                .home
                .as_deref()
                .filter(|home| home.is_absolute())
                .and_then(|home| path.strip_prefix(home).ok())
                .filter(|rest| !rest.as_os_str().is_empty()),
            Platform::Other => None,
        };
        match under_home {
            Some(rest) => format!("~/{}", rest.display()),
            None => path.display().to_string(),
        }
    }

    /// [`Self::file`] as shown to the user where a dialog names its file, or in its place why
    /// there is none and the way out. Short, because it shares a line.
    pub fn file_label(&self) -> String {
        match self.file() {
            Some(file) => self.display(file),
            None => "no configuration folder (set GLINTDIFF_CONFIG)".to_string(),
        }
    }

    /// The custom theme files as shown to the user (`…/themes/*.toml`), or `None` when there
    /// is no themes directory.
    pub fn theme_files_label(&self) -> Option<String> {
        let dir = self.themes_dir()?;
        Some(self.display(&dir.join("*.toml")))
    }

    /// Reads the settings: from [`Self::read_file`], and the defaults when no file is there.
    pub fn load(&self) -> Result<AppConfig> {
        match self.read_file() {
            Some(path) => AppConfig::load_from(path),
            None => Ok(AppConfig::default()),
        }
    }

    /// [`Self::load`] for whatever goes on without the settings when they cannot be read, with
    /// the reason: the defaults, marked so that nobody is asked for anything the reader may have
    /// switched off ([`IssueLinksConfig::unread`](crate::issue_links::IssueLinksConfig::unread)).
    pub fn load_or_defaults(&self) -> (AppConfig, Option<crate::CoreError>) {
        match self.load() {
            Ok(config) => (config, None),
            Err(e) => {
                let mut config = AppConfig::default();
                config.issue_links.unread = true;
                (config, Some(e))
            }
        }
    }

    /// Makes the settings file say what `config` says and leaves the rest of it as it is
    /// ([`crate::config_write`]). An app that changes some settings writes only those, with
    /// [`Self::write`]. The old macOS file is never written; when it was the one being read,
    /// the result says so.
    pub fn save(&self, config: &AppConfig) -> Result<SavedConfig> {
        Ok(self.write_all(config)?.saved)
    }
}

/// The status line of a start. `own` is what startup itself has to report (a theme that could
/// not be loaded) and `moved_notice` is [`ConfigPaths::moved_notice`]. With both, the problem
/// comes first and the notice after it, so neither hides the other; a line that is too long is
/// cut at its end, and the notice is repeated by the save that moves the settings.
pub fn startup_status(own: Option<String>, moved_notice: Option<String>) -> Option<String> {
    match (own, moved_notice) {
        (Some(own), Some(notice)) => Some(format!("{own} · {notice}")),
        (own, notice) => own.or(notice),
    }
}

/// Why a save has nowhere to go when there is no configuration file path, and the way out.
pub(crate) const NO_FILE: &str =
    "no configuration folder to keep config.toml in (set GLINTDIFF_CONFIG to a file path)";

/// The per-user configuration directory `glintdiff/` goes into.
fn config_base_dir(env: &PathEnv) -> Option<PathBuf> {
    match env.platform {
        Platform::MacOs | Platform::Unix => env
            .xdg_config_home
            .as_ref()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| env.home.as_ref().map(|home| home.join(".config"))),
        Platform::Other => env.system_config_dir.clone(),
    }
}

/// The per-user state directory `glintdiff/` goes into.
fn state_base_dir(env: &PathEnv) -> Option<PathBuf> {
    match env.platform {
        Platform::MacOs | Platform::Unix => env
            .xdg_state_home
            .as_ref()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                env.home
                    .as_ref()
                    .map(|home| home.join(".local").join("state"))
            }),
        Platform::Other => env.system_state_dir.clone(),
    }
}

/// A save of the settings that succeeded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedConfig {
    /// The file that was written.
    pub path: PathBuf,
    /// `path` as shown to the user.
    shown: String,
    /// The old macOS file, as shown to the user, when this save is the one that moved the
    /// settings out of it.
    left_in_place: Option<String>,
}

impl SavedConfig {
    pub(crate) fn new(path: PathBuf, shown: String, left_in_place: Option<String>) -> Self {
        Self {
            path,
            shown,
            left_in_place,
        }
    }

    /// Whether this save is the one that moved the settings out of the old macOS file.
    pub fn moved(&self) -> bool {
        self.left_in_place.is_some()
    }

    /// The status line for the save. The save that moves the settings out of the old macOS
    /// file names both files, once: the next save finds the new file and says only where it
    /// wrote.
    pub fn message(&self) -> String {
        match &self.left_in_place {
            Some(old) => format!(
                "Saved settings to {}. The old file {old} was left in place and is no longer \
                 read.",
                self.shown
            ),
            None => format!("Saved settings to {}", self.shown),
        }
    }
}

#[cfg(test)]
mod tests {
    //! The tests for macOS and Linux inputs write those platforms' paths out (`/home/ada`,
    //! `~/…`), which only a Unix host reads the same way, so they run on Unix hosts. The
    //! Windows rule takes no part of a path apart and is tested on every host.

    #[cfg(unix)]
    use std::fs;

    use super::*;
    use crate::config_write::ConfigChanges;
    use crate::issue_links::HostSide;

    #[cfg(unix)]
    fn env(platform: Platform, home: &Path) -> PathEnv {
        PathEnv {
            platform,
            home: Some(home.to_path_buf()),
            ..PathEnv::default()
        }
    }

    #[cfg(unix)]
    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[cfg(unix)]
    fn old_mac_dir(home: &Path) -> PathBuf {
        home.join("Library/Application Support/glintdiff")
    }

    #[cfg(unix)]
    #[test]
    fn macos_keeps_the_configuration_in_dot_config() {
        let home = Path::new("/Users/ada");
        let paths = ConfigPaths::from_env(&env(Platform::MacOs, home));
        assert_eq!(
            paths.file(),
            Some(Path::new("/Users/ada/.config/glintdiff/config.toml"))
        );
        assert_eq!(
            paths.themes_dir(),
            Some(Path::new("/Users/ada/.config/glintdiff/themes"))
        );
        assert_eq!(
            paths.theme_dirs(),
            [
                PathBuf::from("/Users/ada/Library/Application Support/glintdiff/themes"),
                PathBuf::from("/Users/ada/.config/glintdiff/themes"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn linux_resolves_what_it_always_did() {
        let home = Path::new("/home/ada");
        let paths = ConfigPaths::from_env(&env(Platform::Unix, home));
        assert_eq!(
            paths.file(),
            Some(Path::new("/home/ada/.config/glintdiff/config.toml"))
        );
        assert_eq!(
            paths.theme_dirs(),
            [PathBuf::from("/home/ada/.config/glintdiff/themes")]
        );
        // No other location is ever read there.
        assert_eq!(paths.old_file_in_use(), None);
        assert_eq!(paths.moved_notice(), None);
    }

    #[cfg(unix)]
    #[test]
    fn an_absolute_xdg_config_home_is_used_on_macos_and_linux() {
        for platform in [Platform::MacOs, Platform::Unix] {
            let paths = ConfigPaths::from_env(&PathEnv {
                xdg_config_home: Some("/xdg".into()),
                ..env(platform, Path::new("/home/ada"))
            });
            assert_eq!(
                paths.file(),
                Some(Path::new("/xdg/glintdiff/config.toml")),
                "{platform:?}"
            );
            assert_eq!(
                paths.themes_dir(),
                Some(Path::new("/xdg/glintdiff/themes")),
                "{platform:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_relative_or_empty_xdg_config_home_is_ignored() {
        for platform in [Platform::MacOs, Platform::Unix] {
            for value in ["", "config", "./config", "../config"] {
                let paths = ConfigPaths::from_env(&PathEnv {
                    xdg_config_home: Some(value.into()),
                    ..env(platform, Path::new("/home/ada"))
                });
                assert_eq!(
                    paths.file(),
                    Some(Path::new("/home/ada/.config/glintdiff/config.toml")),
                    "{platform:?} {value:?}"
                );
            }
        }
    }

    #[test]
    fn windows_uses_the_system_directory_and_nothing_else() {
        let appdata = PathBuf::from(r"C:\Users\ada\AppData\Roaming");
        let paths = ConfigPaths::from_env(&PathEnv {
            platform: Platform::Other,
            home: Some(PathBuf::from(r"C:\Users\ada")),
            // Not a Windows convention: must not move anything there.
            xdg_config_home: Some("/xdg".into()),
            system_config_dir: Some(appdata.clone()),
            explicit_file: None,
            ..PathEnv::default()
        });
        assert_eq!(
            paths.file(),
            Some(appdata.join("glintdiff").join("config.toml").as_path())
        );
        assert_eq!(
            paths.theme_dirs(),
            [appdata.join("glintdiff").join("themes")]
        );
        assert_eq!(paths.old_file_in_use(), None);
        // Shown as it is: `~` is not how a path is written there.
        let file = paths.file().unwrap().to_path_buf();
        assert_eq!(paths.display(&file), file.display().to_string());
    }

    #[cfg(unix)]
    #[test]
    fn the_unix_rule_is_the_one_the_platform_library_applies_on_linux() {
        // What `dirs::config_dir()` does on Linux, which this replaced there: the two must
        // agree for every environment, or a Linux user's configuration would move.
        fn library(xdg: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
            xdg.map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| home.map(|h| Path::new(h).join(".config")))
        }
        for xdg in [None, Some(""), Some("rel"), Some("/xdg")] {
            for home in [None, Some("/home/ada")] {
                let paths = ConfigPaths::from_env(&PathEnv {
                    platform: Platform::Unix,
                    home: home.map(PathBuf::from),
                    xdg_config_home: xdg.map(OsString::from),
                    ..PathEnv::default()
                });
                let expected =
                    library(xdg, home).map(|dir| dir.join("glintdiff").join("config.toml"));
                assert_eq!(paths.file(), expected.as_deref(), "{xdg:?} {home:?}");
            }
        }
    }

    /// On the platforms where nothing was to change, the process resolves what the platform
    /// library gives, as before.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn this_platform_resolves_the_directory_it_did_before() {
        let from_process = PathEnv {
            explicit_file: None,
            ..PathEnv::from_process()
        };
        let paths = ConfigPaths::from_env(&from_process);
        let before = dirs::config_dir().map(|dir| dir.join("glintdiff"));
        assert_eq!(
            paths.file(),
            before
                .as_ref()
                .map(|dir| dir.join("config.toml"))
                .as_deref()
        );
        assert_eq!(
            paths.themes_dir(),
            before.as_ref().map(|dir| dir.join("themes")).as_deref()
        );
    }

    #[cfg(unix)]
    #[test]
    fn glintdiff_config_names_the_file_on_every_platform() {
        for platform in [Platform::MacOs, Platform::Unix, Platform::Other] {
            let paths = ConfigPaths::from_env(&PathEnv {
                explicit_file: Some("/elsewhere/my.toml".into()),
                system_config_dir: Some(PathBuf::from("/appdata")),
                ..env(platform, Path::new("/home/ada"))
            });
            assert_eq!(
                paths.file(),
                Some(Path::new("/elsewhere/my.toml")),
                "{platform:?}"
            );
            // The themes directory stays where the platform has it.
            let themes = paths.themes_dir().unwrap();
            assert!(themes.ends_with("glintdiff/themes"), "{themes:?}");
            assert!(!themes.starts_with("/elsewhere"), "{themes:?}");
        }
        // An empty value is no value.
        let paths = ConfigPaths::from_env(&PathEnv {
            explicit_file: Some("".into()),
            ..env(Platform::Unix, Path::new("/home/ada"))
        });
        assert_eq!(
            paths.file(),
            Some(Path::new("/home/ada/.config/glintdiff/config.toml"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn glintdiff_config_is_never_replaced_by_the_old_macos_file() {
        let home = tempfile::tempdir().unwrap();
        write(
            &old_mac_dir(home.path()).join("config.toml"),
            "[diff]\ncontext_lines = 7\n",
        );
        let missing = home.path().join("missing.toml");
        let paths = ConfigPaths::from_env(&PathEnv {
            explicit_file: Some(missing.clone().into()),
            ..env(Platform::MacOs, home.path())
        });
        assert_eq!(paths.old_file_in_use(), None);
        assert_eq!(paths.read_file(), Some(missing.as_path()));
        assert_eq!(paths.load().unwrap(), AppConfig::default());
        assert_eq!(paths.moved_notice(), None);
    }

    #[test]
    fn without_a_home_directory_there_is_no_path_and_saving_says_what_to_do() {
        for platform in [Platform::MacOs, Platform::Unix, Platform::Other] {
            let paths = ConfigPaths::from_env(&PathEnv {
                platform,
                ..PathEnv::default()
            });
            assert_eq!(paths.file(), None);
            assert_eq!(paths.read_file(), None);
            assert!(paths.theme_dirs().is_empty());
            assert_eq!(paths.theme_files_label(), None);
            assert_eq!(paths.load().unwrap(), AppConfig::default());
            let err = paths.save(&AppConfig::default()).unwrap_err().to_string();
            assert!(err.contains("GLINTDIFF_CONFIG"), "{err}");
            assert!(paths.file_label().contains("GLINTDIFF_CONFIG"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_fresh_macos_install_reads_defaults_and_writes_dot_config() {
        let home = tempfile::tempdir().unwrap();
        let paths = ConfigPaths::from_env(&env(Platform::MacOs, home.path()));
        let new_file = home.path().join(".config/glintdiff/config.toml");

        assert_eq!(paths.read_file(), Some(new_file.as_path()));
        assert_eq!(paths.load().unwrap(), AppConfig::default());
        assert_eq!(paths.moved_notice(), None);

        let mut config = AppConfig::default();
        config.diff.context_lines = 9;
        let saved = paths.save(&config).unwrap();
        assert_eq!(saved.path, new_file);
        assert_eq!(saved.left_in_place, None);
        assert_eq!(
            saved.message(),
            "Saved settings to ~/.config/glintdiff/config.toml"
        );
        assert_eq!(paths.load().unwrap(), config);
        // Nothing was created where the configuration used to be.
        assert!(!home.path().join("Library").exists());
    }

    #[cfg(unix)]
    #[test]
    fn settings_saved_before_the_move_are_read_and_the_first_save_moves_them() {
        let home = tempfile::tempdir().unwrap();
        let old_file = old_mac_dir(home.path()).join("config.toml");
        let old_text = "[diff]\ncontext_lines = 7\n";
        write(&old_file, old_text);
        let new_file = home.path().join(".config/glintdiff/config.toml");
        let paths = ConfigPaths::from_env(&env(Platform::MacOs, home.path()));

        // Nothing appears reset: the old file is the one read.
        assert_eq!(paths.old_file_in_use(), Some(old_file.as_path()));
        assert_eq!(paths.read_file(), Some(old_file.as_path()));
        let loaded = paths.load().unwrap();
        assert_eq!(loaded.diff.context_lines, 7);
        // Reading wrote nothing.
        assert!(!home.path().join(".config").exists());

        // The start says where the settings came from and where they are kept now.
        assert_eq!(
            paths.moved_notice().as_deref(),
            Some(
                "Settings now live in ~/.config/glintdiff/config.toml; they are read from \
                 ~/Library/Application Support/glintdiff/config.toml until you change \
                 a setting (the old file is kept)."
            )
        );
        // The file a save goes to is the new one from the start.
        assert_eq!(paths.file(), Some(new_file.as_path()));

        // The first save writes the new file, leaves the old one as it was, and says so.
        let mut edited = loaded.clone();
        edited.diff.context_lines = 5;
        let saved = paths.save(&edited).unwrap();
        assert_eq!(saved.path, new_file);
        assert!(saved.left_in_place.is_some());
        assert_eq!(
            saved.message(),
            "Saved settings to ~/.config/glintdiff/config.toml. The old file \
             ~/Library/Application Support/glintdiff/config.toml was left in place and is no \
             longer read."
        );
        assert_eq!(fs::read_to_string(&old_file).unwrap(), old_text);
        let entries: Vec<_> = fs::read_dir(old_mac_dir(home.path()))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, ["config.toml"], "nothing new in the old directory");

        // From then on the new file is read, and nothing is said again.
        assert_eq!(paths.old_file_in_use(), None);
        assert_eq!(paths.read_file(), Some(new_file.as_path()));
        assert_eq!(paths.load().unwrap().diff.context_lines, 5);
        assert_eq!(paths.moved_notice(), None);
        let again = paths.save(&edited).unwrap();
        assert_eq!(again.left_in_place, None);
        assert_eq!(
            again.message(),
            "Saved settings to ~/.config/glintdiff/config.toml"
        );
        assert_eq!(fs::read_to_string(&old_file).unwrap(), old_text);
    }

    #[cfg(unix)]
    #[test]
    fn with_a_file_in_both_places_the_new_one_is_read() {
        let home = tempfile::tempdir().unwrap();
        let old_file = old_mac_dir(home.path()).join("config.toml");
        write(&old_file, "[diff]\ncontext_lines = 7\n");
        let new_file = home.path().join(".config/glintdiff/config.toml");
        write(&new_file, "[diff]\ncontext_lines = 2\n");
        let paths = ConfigPaths::from_env(&env(Platform::MacOs, home.path()));

        assert_eq!(paths.old_file_in_use(), None);
        assert_eq!(paths.read_file(), Some(new_file.as_path()));
        assert_eq!(paths.load().unwrap().diff.context_lines, 2);
        assert_eq!(paths.moved_notice(), None);
        assert_eq!(
            paths.save(&AppConfig::default()).unwrap().left_in_place,
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_new_file_that_does_not_parse_is_an_error_not_a_reason_to_read_the_old_one() {
        let home = tempfile::tempdir().unwrap();
        write(
            &old_mac_dir(home.path()).join("config.toml"),
            "[diff]\ncontext_lines = 7\n",
        );
        write(
            &home.path().join(".config/glintdiff/config.toml"),
            "not toml [",
        );
        let paths = ConfigPaths::from_env(&env(Platform::MacOs, home.path()));
        assert_eq!(paths.old_file_in_use(), None);
        assert!(paths.load().is_err());
    }

    #[test]
    fn settings_that_cannot_be_read_ask_no_host_and_are_no_change() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("config.toml");
        std::fs::write(&file, "not toml [").unwrap();
        let paths = ConfigPaths::for_file(&file);
        let (config, problem) = paths.load_or_defaults();
        assert!(problem.is_some());
        assert_eq!(
            config.issue_links.host_left_out(),
            Some(HostSide::SettingsUnread)
        );
        // That is no setting: nothing says that the reader changed one, and no change drops it.
        assert!(config.issue_links.is_default());
        let mut changed = config.clone();
        changed.diff.context_lines = 9;
        let change = ConfigChanges::between(&config, &changed);
        assert_eq!(change.applied_to(&config).unwrap(), changed);
        let mut on = config.clone();
        on.issue_links.unread = false;
        assert!(ConfigChanges::between(&on, &config).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_save_that_cannot_write_the_new_location_leaves_the_old_file_in_effect() {
        let home = tempfile::tempdir().unwrap();
        let old_file = old_mac_dir(home.path()).join("config.toml");
        let old_text = "[diff]\ncontext_lines = 7\n";
        write(&old_file, old_text);
        // `~/.config` is a file, so the configuration directory cannot be created.
        fs::write(home.path().join(".config"), "in the way").unwrap();
        let paths = ConfigPaths::from_env(&env(Platform::MacOs, home.path()));

        assert_eq!(paths.read_file(), Some(old_file.as_path()));
        assert_eq!(paths.load().unwrap().diff.context_lines, 7);

        let mut edited = paths.load().unwrap();
        edited.diff.context_lines = 5;
        let err = paths.save(&edited).unwrap_err().to_string();
        assert!(
            err.contains("cannot write ~/.config/glintdiff/config.toml: "),
            "the error names the file it could not write: {err}"
        );

        // The old file is untouched and still the one read; nothing was half-written.
        assert_eq!(fs::read_to_string(&old_file).unwrap(), old_text);
        assert_eq!(paths.read_file(), Some(old_file.as_path()));
        assert_eq!(paths.load().unwrap().diff.context_lines, 7);
        assert!(paths.moved_notice().is_some());
        assert_eq!(
            fs::read_to_string(home.path().join(".config")).unwrap(),
            "in the way"
        );
        let mut top: Vec<_> = fs::read_dir(home.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        top.sort();
        assert_eq!(top, [".config", "Library"]);
        let old_entries: Vec<_> = fs::read_dir(old_mac_dir(home.path()))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(old_entries, ["config.toml"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_save_of_invalid_settings_writes_nothing_and_keeps_its_own_message() {
        let home = tempfile::tempdir().unwrap();
        let paths = ConfigPaths::from_env(&env(Platform::MacOs, home.path()));
        let mut invalid = AppConfig::default();
        invalid.diff.context_lines = crate::config::MAX_CONTEXT_LINES + 1;
        let err = paths.save(&invalid).unwrap_err().to_string();
        assert!(err.contains("diff.context_lines"), "{err}");
        assert!(!home.path().join(".config").exists());
    }

    #[cfg(unix)]
    #[test]
    fn themes_are_loaded_from_both_macos_directories_and_the_new_one_wins_by_file_name() {
        use crate::theme::{Rgb, ThemeRegistry};

        let home = tempfile::tempdir().unwrap();
        let old_themes = old_mac_dir(home.path()).join("themes");
        let new_themes = home.path().join(".config/glintdiff/themes");
        let theme = |label: &str, bg: &str| {
            format!("extends = \"dark\"\nlabel = \"{label}\"\n\n[chrome]\nbg = \"{bg}\"\n")
        };
        write(
            &old_themes.join("oceanic.toml"),
            &theme("Old Oceanic", "#102030"),
        );
        write(
            &old_themes.join("shared.toml"),
            &theme("Old Shared", "#111111"),
        );
        // A file in the old directory that does not parse is a warning, not the end of loading.
        write(&old_themes.join("broken.toml"), "label = [");
        let paths = ConfigPaths::from_env(&env(Platform::MacOs, home.path()));

        // Only the old directory exists: its themes are there.
        let reg = ThemeRegistry::load_from_dirs(&AppConfig::default(), &paths.theme_dirs());
        assert_eq!(
            reg.resolve("oceanic", true, None).theme.label,
            "Old Oceanic"
        );
        assert_eq!(reg.resolve("shared", true, None).theme.label, "Old Shared");
        assert_eq!(reg.warnings.len(), 1, "{:?}", reg.warnings);
        assert!(
            reg.warnings[0].contains("broken.toml"),
            "{:?}",
            reg.warnings
        );

        // A theme dropped into the new directory hides none of the old ones, and a file of the
        // same name is taken from the new directory.
        write(&new_themes.join("fresh.toml"), &theme("Fresh", "#203040"));
        write(
            &new_themes.join("shared.toml"),
            &theme("New Shared", "#222222"),
        );
        let reg = ThemeRegistry::load_from_dirs(&AppConfig::default(), &paths.theme_dirs());
        assert_eq!(
            reg.resolve("oceanic", true, None).theme.label,
            "Old Oceanic"
        );
        assert_eq!(reg.resolve("fresh", true, None).theme.label, "Fresh");
        let shared = reg.resolve("shared", true, None).theme;
        assert_eq!(shared.label, "New Shared");
        assert_eq!(shared.chrome.bg, Rgb::from_hex(0x222222));
        assert_eq!(reg.warnings.len(), 1, "{:?}", reg.warnings);

        // Saving the settings moves `config.toml` only: the old themes stay readable.
        paths.save(&AppConfig::default()).unwrap();
        let reg = ThemeRegistry::load_from_dirs(&AppConfig::default(), &paths.theme_dirs());
        assert_eq!(
            reg.resolve("oceanic", true, None).theme.label,
            "Old Oceanic"
        );

        // On Linux the directory under `Library` is nobody's: it is not read.
        let linux = ConfigPaths::from_env(&env(Platform::Unix, home.path()));
        let reg = ThemeRegistry::load_from_dirs(&AppConfig::default(), &linux.theme_dirs());
        assert_ne!(
            reg.resolve("oceanic", true, None).theme.label,
            "Old Oceanic"
        );
        assert_eq!(reg.resolve("fresh", true, None).theme.label, "Fresh");
    }

    #[cfg(unix)]
    #[test]
    fn the_old_macos_file_follows_xdg_config_home_too() {
        // The new location is wherever `XDG_CONFIG_HOME` puts it; the old file is still read
        // while nothing is there.
        let home = tempfile::tempdir().unwrap();
        let xdg = tempfile::tempdir().unwrap();
        let old_file = old_mac_dir(home.path()).join("config.toml");
        write(&old_file, "[diff]\ncontext_lines = 7\n");
        // A file in `~/.config` is not the configuration when `XDG_CONFIG_HOME` is set.
        write(
            &home.path().join(".config/glintdiff/config.toml"),
            "[diff]\ncontext_lines = 2\n",
        );
        let paths = ConfigPaths::from_env(&PathEnv {
            xdg_config_home: Some(xdg.path().into()),
            ..env(Platform::MacOs, home.path())
        });
        assert_eq!(paths.read_file(), Some(old_file.as_path()));
        let saved = paths.save(&paths.load().unwrap()).unwrap();
        assert_eq!(saved.path, xdg.path().join("glintdiff/config.toml"));
        assert!(saved.left_in_place.is_some());
        assert_eq!(paths.read_file(), Some(saved.path.as_path()));
    }

    #[cfg(unix)]
    #[test]
    fn xdg_config_home_pointed_at_the_old_macos_directory_has_no_old_location() {
        let home = Path::new("/Users/ada");
        let paths = ConfigPaths::from_env(&PathEnv {
            xdg_config_home: Some("/Users/ada/Library/Application Support".into()),
            ..env(Platform::MacOs, home)
        });
        assert_eq!(
            paths.file(),
            Some(Path::new(
                "/Users/ada/Library/Application Support/glintdiff/config.toml"
            ))
        );
        assert_eq!(paths.theme_dirs().len(), 1);
        assert_eq!(paths.old_file_in_use(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_path_outside_the_home_directory_is_shown_whole() {
        let paths = ConfigPaths::from_env(&PathEnv {
            xdg_config_home: Some("/xdg".into()),
            ..env(Platform::MacOs, Path::new("/Users/ada"))
        });
        assert_eq!(paths.file_label(), "/xdg/glintdiff/config.toml");
        assert_eq!(
            paths.theme_files_label().as_deref(),
            Some("/xdg/glintdiff/themes/*.toml")
        );
        let paths = ConfigPaths::from_env(&env(Platform::MacOs, Path::new("/Users/ada")));
        assert_eq!(paths.file_label(), "~/.config/glintdiff/config.toml");
        assert_eq!(
            paths.theme_files_label().as_deref(),
            Some("~/.config/glintdiff/themes/*.toml")
        );
        // The home directory itself, and a sibling that only shares its spelling, are not
        // abbreviated.
        assert_eq!(paths.display(Path::new("/Users/ada")), "/Users/ada");
        assert_eq!(paths.display(Path::new("/Users/adam/x")), "/Users/adam/x");
    }

    #[test]
    fn the_status_line_of_a_start_keeps_a_problem_and_the_notice() {
        let (problem, notice) = ("Theme 'x' not found".to_string(), "moved".to_string());
        assert_eq!(startup_status(None, None), None);
        assert_eq!(
            startup_status(Some(problem.clone()), None),
            Some(problem.clone())
        );
        assert_eq!(
            startup_status(None, Some(notice.clone())),
            Some(notice.clone())
        );
        assert_eq!(
            startup_status(Some(problem), Some(notice)).as_deref(),
            Some("Theme 'x' not found · moved")
        );
    }

    #[test]
    fn a_file_the_caller_names_is_read_and_written_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("custom.toml");
        let paths = ConfigPaths::for_file(&file);
        assert_eq!(paths.read_file(), Some(file.as_path()));
        assert!(paths.theme_dirs().is_empty());
        let saved = paths.save(&AppConfig::default()).unwrap();
        assert_eq!(saved.path, file);
        assert_eq!(
            saved.message(),
            format!("Saved settings to {}", file.display())
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_recent_list_is_kept_in_the_state_directory() {
        let home = Path::new("/home/ada");
        for platform in [Platform::Unix, Platform::MacOs] {
            let paths = ConfigPaths::from_env(&env(platform, home));
            assert_eq!(
                paths.recent_file(),
                Some(Path::new("/home/ada/.local/state/glintdiff/recent.json"))
            );
            assert_eq!(
                paths.crash_dir(),
                Some(Path::new("/home/ada/.local/state/glintdiff/crashes"))
            );
            assert_eq!(
                paths.review_queue_file(),
                Some(Path::new(
                    "/home/ada/.local/state/glintdiff/review_queue.json"
                ))
            );
            assert_eq!(
                paths.review_queue_snooze_file(),
                Some(Path::new(
                    "/home/ada/.local/state/glintdiff/review_queue_snoozed.json"
                ))
            );
            assert_eq!(
                paths.code_mode_trust_file(),
                Some(Path::new(
                    "/home/ada/.local/state/glintdiff/code_mode_trust.json"
                ))
            );
            assert_eq!(
                paths.window_layout_file(),
                Some(Path::new("/home/ada/.local/state/glintdiff/window.json"))
            );
            // `XDG_STATE_HOME` moves it when it is an absolute path, and only then.
            let paths = ConfigPaths::from_env(&PathEnv {
                xdg_state_home: Some("/var/state/ada".into()),
                ..env(platform, home)
            });
            assert_eq!(
                paths.recent_file(),
                Some(Path::new("/var/state/ada/glintdiff/recent.json"))
            );
            assert_eq!(
                paths.crash_dir(),
                Some(Path::new("/var/state/ada/glintdiff/crashes"))
            );
            let paths = ConfigPaths::from_env(&PathEnv {
                xdg_state_home: Some("state".into()),
                ..env(platform, home)
            });
            assert_eq!(
                paths.recent_file(),
                Some(Path::new("/home/ada/.local/state/glintdiff/recent.json"))
            );
            // Neither of the two variables about configuration moves it.
            let paths = ConfigPaths::from_env(&PathEnv {
                explicit_file: Some("/etc/glintdiff.toml".into()),
                xdg_config_home: Some("/var/config/ada".into()),
                ..env(platform, home)
            });
            assert_eq!(
                paths.recent_file(),
                Some(Path::new("/home/ada/.local/state/glintdiff/recent.json"))
            );
        }
    }

    #[test]
    fn windows_keeps_the_recent_list_in_local_application_data() {
        let local = Path::new("local-app-data");
        let paths = ConfigPaths::from_env(&PathEnv {
            platform: Platform::Other,
            system_state_dir: Some(local.to_path_buf()),
            // Read on the other platforms only.
            xdg_state_home: Some("/var/state/ada".into()),
            ..PathEnv::default()
        });
        assert_eq!(
            paths.recent_file(),
            Some(local.join("glintdiff").join("recent.json").as_path())
        );
        assert_eq!(
            paths.crash_dir(),
            Some(local.join("glintdiff").join("crashes").as_path())
        );
    }

    #[test]
    fn without_a_state_directory_there_is_no_recent_list() {
        assert_eq!(ConfigPaths::default().recent_file(), None);
        assert_eq!(ConfigPaths::for_file("custom.toml").recent_file(), None);
        let homeless = ConfigPaths::from_env(&PathEnv {
            platform: Platform::Unix,
            ..PathEnv::default()
        });
        assert_eq!(homeless.recent_file(), None);
        assert_eq!(homeless.crash_dir(), None);
        assert_eq!(homeless.review_queue_file(), None);
        assert_eq!(homeless.review_queue_snooze_file(), None);
        assert_eq!(homeless.code_mode_trust_file(), None);
        assert_eq!(homeless.window_layout_file(), None);
        assert_eq!(ConfigPaths::default().code_mode_trust_file(), None);
        assert_eq!(
            ConfigPaths::for_file("custom.toml").code_mode_trust_file(),
            None
        );
        assert_eq!(ConfigPaths::default().crash_dir(), None);
        assert_eq!(ConfigPaths::default().review_queue_file(), None);
        assert_eq!(ConfigPaths::default().review_queue_snooze_file(), None);
        assert_eq!(
            ConfigPaths::for_file("custom.toml").review_queue_file(),
            None
        );
    }
}
