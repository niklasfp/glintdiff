//! Frontend-neutral update status model, auto-check suppression policy, persisted sequence
//! high-water mark (`updates.json`), and shared status wording for CLI, TUI, and GUI.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::APP_VERSION;
use crate::config::{UpdateChannel, UpdateCheckMode};

use super::trust::SequenceState;
use super::{RELEASES_PAGE_URL, UpdateError, UpdateProduct};

const STATE_SCHEMA: u32 = 1;
const MAX_STATE_BYTES: u64 = 64 * 1024;
static STATE_WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Inputs deciding whether an automatic startup/periodic update check may run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutoCheckInputs {
    pub mode: UpdateCheckMode,
    pub headless: bool,
    pub mcp: bool,
    pub ci: bool,
    pub debug_build: bool,
}

impl AutoCheckInputs {
    /// Evaluates inputs for the current process given `mode`, `headless`, and `mcp`.
    pub fn for_process(mode: UpdateCheckMode, headless: bool, mcp: bool) -> Self {
        Self {
            mode,
            headless,
            mcp,
            ci: ci_environment_detected(),
            debug_build: cfg!(debug_assertions),
        }
    }
}

/// Returns `true` only when automatic background update checks are explicitly enabled and allowed.
///
/// Under default config (`UpdateCheckMode::Manual`), or in headless, `--mcp`, CI, or debug/source
/// builds, this always returns `false` so zero network calls happen on startup.
pub const fn should_auto_check(inputs: AutoCheckInputs) -> bool {
    matches!(inputs.mode, UpdateCheckMode::Auto)
        && !inputs.headless
        && !inputs.mcp
        && !inputs.ci
        && !inputs.debug_build
}

/// Detects common CI environment variables where background update checks must stay silent.
pub fn ci_environment_detected() -> bool {
    const VARS: [&str; 6] = [
        "CI",
        "GITHUB_ACTIONS",
        "BUILDKITE",
        "GITLAB_CI",
        "CIRCLECI",
        "JENKINS_URL",
    ];
    VARS.iter()
        .any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()))
}

/// Persisted local update verification state stored in `$XDG_STATE_HOME/glintdiff/updates.json`
/// (or `%LOCALAPPDATA%\glintdiff\updates.json` on Windows).
///
/// Monotonic sequence high-water marks are keyed by `(channel, target_key)` so CLI and GUI checks
/// (which inspect different targets of the same manifest) and `stable` vs `prerelease` checks
/// never collide as false equivocation or downgrades.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStateFile {
    pub schema: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sequences: BTreeMap<String, SequenceState>,
}

impl UpdateStateFile {
    /// Loads persisted update state tolerantly: missing, unreadable, oversized, or unknown-schema
    /// files yield an empty default state.
    pub fn load(path: &Path) -> Self {
        let Ok(meta) = std::fs::metadata(path) else {
            return Self::new();
        };
        if !meta.is_file() || meta.len() > MAX_STATE_BYTES {
            return Self::new();
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::new();
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(state) if state.schema == STATE_SCHEMA => state,
            _ => Self::new(),
        }
    }

    pub fn new() -> Self {
        Self {
            schema: STATE_SCHEMA,
            sequences: BTreeMap::new(),
        }
    }

    /// Canonical key partitioning monotonic sequence tracking by channel and target key.
    pub fn sequence_key(channel: &str, target_key: &str) -> String {
        format!("{channel}:{target_key}")
    }

    /// Returns the persisted high-water mark for `(channel, target_key)`, if any.
    pub fn get_sequence(&self, channel: &str, target_key: &str) -> Option<&SequenceState> {
        self.sequences.get(&Self::sequence_key(channel, target_key))
    }

    /// Updates the persisted high-water mark for `(channel, target_key)`.
    pub fn set_sequence(&mut self, channel: &str, target_key: &str, state: SequenceState) {
        self.sequences
            .insert(Self::sequence_key(channel, target_key), state);
    }

    /// Atomically persists update state with owner-only permissions (`0600` on Unix).
    pub fn save(&self, path: &Path) -> Result<(), UpdateError> {
        let parent = path
            .parent()
            .ok_or_else(|| UpdateError::io("update state path has no parent directory"))?;
        std::fs::create_dir_all(parent)
            .map_err(|e| UpdateError::io(format!("creating update state directory: {e}")))?;

        let mut payload = self.clone();
        payload.schema = STATE_SCHEMA;
        let bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|e| UpdateError::format(format!("serializing update state: {e}")))?;

        let seq = STATE_WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("updates.json");
        let tmp_path = parent.join(format!(".{name}.tmp.{}.{seq}", std::process::id()));

        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp_path)
            .map_err(|e| UpdateError::io(format!("creating temporary update state: {e}")))?;
        file.write_all(&bytes)
            .map_err(|e| UpdateError::io(format!("writing temporary update state: {e}")))?;
        file.sync_data()
            .map_err(|e| UpdateError::io(format!("syncing temporary update state: {e}")))?;
        drop(file);

        std::fs::rename(&tmp_path, path).map_err(|e| {
            std::fs::remove_file(&tmp_path).ok();
            UpdateError::io(format!("persisting update state: {e}"))
        })?;
        Ok(())
    }
}

/// Whether the running binary can self-replace in place or falls back to guided download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallCapability {
    /// Verified payloads can be downloaded, staged, and swapped in place on restart.
    InPlace,
    /// Check and verify signed manifests, then guide the user to the release download.
    DownloadOnly { reason: String },
}

impl InstallCapability {
    pub fn is_in_place(&self) -> bool {
        matches!(self, Self::InPlace)
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::InPlace => "in-place self-update",
            Self::DownloadOnly { .. } => "download link",
        }
    }
}

/// Verified metadata for a newer release discovered by an update check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AvailableUpdate {
    pub version: String,
    pub channel: String,
    pub sequence: u64,
    pub target_key: String,
    pub download_url: String,
    pub release_url: String,
    pub size: u64,
    pub sha256: String,
    pub upgrade_hint: String,
}

/// What an update check on the stable channel says while every release is a prerelease.
pub const NO_STABLE_RELEASE: &str = "There is no stable release yet.";

/// How a reviewer in either app gets alphas instead: the `Release channel` setting.
pub const NO_STABLE_RELEASE_APP_HINT: &str =
    "Set Release channel to Prerelease in Settings to get alphas.";

/// How a reviewer at the command line gets alphas instead.
pub const NO_STABLE_RELEASE_CLI_HINT: &str = "Run glintdiff update --channel prerelease to get alphas, or set channel = \"prerelease\" under [updates] in config.toml.";

/// Outcome of a completed update check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdateCheckOutcome {
    UpToDate {
        current_version: String,
        latest_version: String,
    },
    Available(AvailableUpdate),
    /// The stable channel was asked and no stable release is published yet (only prereleases).
    NoStableRelease {
        current_version: String,
    },
}

/// Shared UI state of update checking and (on desktop) download/staging/restart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdateStatus {
    /// No check has run in this session yet.
    #[default]
    Idle,
    /// Fetching and verifying the signed release manifest off the UI thread.
    Checking,
    /// Running version is already current for the selected channel.
    UpToDate { current_version: String },
    /// A newer signed release is available.
    Available(AvailableUpdate),
    /// The stable channel has no release yet; the prerelease channel may have one.
    NoStableRelease { current_version: String },
    /// Desktop app is downloading and streaming-verifying the signed release archive.
    Downloading {
        version: String,
        downloaded: u64,
        total: Option<u64>,
    },
    /// Desktop app is verifying the staged bundle before restart.
    Verifying { version: String },
    /// Desktop app has staged and verified the update; ready to restart through quit consent.
    ReadyToRestart {
        version: String,
        release_url: String,
    },
    /// Handoff is in progress and the app is restarting into the replacement build.
    Restarting { version: String },
    /// Check or staging failed with a clear, non-intrusive sentence.
    Error { message: String },
}

impl UpdateStatus {
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking
                | Self::Downloading { .. }
                | Self::Verifying { .. }
                | Self::Restarting { .. }
        )
    }

    pub fn from_outcome(outcome: UpdateCheckOutcome) -> Self {
        match outcome {
            UpdateCheckOutcome::UpToDate {
                current_version, ..
            } => Self::UpToDate { current_version },
            UpdateCheckOutcome::Available(update) => Self::Available(update),
            UpdateCheckOutcome::NoStableRelease { current_version } => {
                Self::NoStableRelease { current_version }
            }
        }
    }

    /// Short one-line summary shared by About dialogs, Settings, status bars, and CLI output.
    pub fn status_line(&self) -> String {
        match self {
            Self::Idle => format!("GlintDiff {APP_VERSION} · Not checked yet"),
            Self::Checking => "Checking for updates…".to_string(),
            Self::UpToDate { current_version } => {
                format!("Up to date (v{current_version})")
            }
            Self::Available(update) => {
                format!("Update available: v{}", update.version)
            }
            Self::NoStableRelease { .. } => {
                format!("{NO_STABLE_RELEASE} {NO_STABLE_RELEASE_APP_HINT}")
            }
            Self::Downloading {
                version,
                downloaded,
                total,
            } => match total.filter(|&t| t > 0) {
                Some(total) => {
                    let pct =
                        (((*downloaded).min(total) as f64 / total as f64) * 100.0).round() as u8;
                    format!("Downloading v{version} ({pct}%)…")
                }
                None => format!("Downloading v{version}…"),
            },
            Self::Verifying { version } => format!("Verifying v{version}…"),
            Self::ReadyToRestart { version, .. } => {
                format!("v{version} verified and ready to install")
            }
            Self::Restarting { version } => format!("Restarting to install v{version}…"),
            Self::Error { message } => format!("Update check failed: {message}"),
        }
    }

    /// Secondary guidance line (upgrade instructions, release URL, or privacy hint).
    pub fn detail_line(&self) -> Option<String> {
        match self {
            Self::Idle => Some("Checks verify an Ed25519-signed release manifest.".to_string()),
            Self::Checking => Some("Fetching signed release manifest from GitHub…".to_string()),
            Self::UpToDate { .. } => {
                Some("Signed manifest verified against trusted release keys.".to_string())
            }
            Self::Available(update) => Some(update.upgrade_hint.clone()),
            Self::NoStableRelease { current_version } => {
                Some(format!("You are running v{current_version}."))
            }
            Self::Downloading { .. } => {
                Some("Verifying exact size and SHA-256 while downloading.".to_string())
            }
            Self::Verifying { .. } => {
                Some("Checking staged executable before replacing the install.".to_string())
            }
            Self::ReadyToRestart { .. } => Some(
                "Unsaved drafts and active assistant tasks are checked before restarting."
                    .to_string(),
            ),
            Self::Restarting { .. } => None,
            Self::Error { .. } => None,
        }
    }

    /// Release page URL when an update is available or ready.
    pub fn release_url(&self) -> Option<&str> {
        match self {
            Self::Available(update) => Some(update.release_url.as_str()),
            Self::ReadyToRestart { release_url, .. } => Some(release_url.as_str()),
            _ => None,
        }
    }
}

/// Platform-appropriate upgrade instructions shown when a newer release is available.
///
/// Shipped text never links to local documentation pages.
pub fn upgrade_hint(product: UpdateProduct, os: &str, arch: &str, can_self_update: bool) -> String {
    if product == UpdateProduct::Gui && can_self_update {
        return "Download and verify in app, then restart to install.".to_string();
    }
    match (product, os, arch) {
        (UpdateProduct::Gui, "macos", "aarch64") => {
            "Download the macOS archive from GitHub Releases or rerun the macOS install script."
                .to_string()
        }
        (UpdateProduct::Gui, "windows", _) => {
            "Download the portable Windows zip from GitHub Releases and replace glintdiff-gui.exe."
                .to_string()
        }
        (UpdateProduct::Gui, "linux", _) => {
            "Download the Linux archive from GitHub Releases, or install with glintdiff-gui --install-linux for in-app updates."
                .to_string()
        }
        (UpdateProduct::Cli, "windows", _) => {
            "Download the Windows zip from GitHub Releases and replace glintdiff.exe on your PATH."
                .to_string()
        }
        (UpdateProduct::Cli, _, _) => {
            "Download the latest archive from GitHub Releases and replace glintdiff on your PATH."
                .to_string()
        }
        _ => "Download the latest release archive from GitHub Releases.".to_string(),
    }
}

/// Concise privacy summary for Settings.
pub const fn privacy_note(mode: UpdateCheckMode) -> &'static str {
    match mode {
        UpdateCheckMode::Manual => {
            "Manual only: GlintDiff makes no update network requests until you ask."
        }
        UpdateCheckMode::Auto => {
            "Checks for signed releases automatically in interactive release builds (and stages updates on supported Linux installs; off in headless, --mcp, CI, and dev builds)."
        }
    }
}

/// Compact label for the `Updates` row in the About Diagnostics tab.
pub fn diagnostics_value(
    mode: UpdateCheckMode,
    channel: UpdateChannel,
    install_mode: &str,
) -> String {
    format!("{} · {} · {install_mode}", mode.key(), channel.key())
}

/// Short label describing how a build updates.
pub const fn install_mode_label(in_place: bool) -> &'static str {
    if in_place {
        "in-place"
    } else {
        "download-only"
    }
}

/// Release page URL for a specific version tag (`vX.Y.Z`), falling back to the latest page.
pub fn release_page_url(web_base: &str, version: &str) -> String {
    let trimmed = version.trim().trim_start_matches('v');
    if trimmed.is_empty() {
        RELEASES_PAGE_URL.to_string()
    } else {
        format!("{}/releases/tag/v{trimmed}", web_base.trim_end_matches('/'))
    }
}

/// Deterministic sample update states for headless UI scenes and snapshot tests.
#[doc(hidden)]
pub mod sample {
    use super::*;

    pub fn available_update(product: UpdateProduct) -> AvailableUpdate {
        let (target_key, archive) = match product {
            UpdateProduct::Gui => (
                "darwin-aarch64",
                "glintdiff-gui-v0.2.0-aarch64-apple-darwin.zip",
            ),
            UpdateProduct::Cli => (
                "cli-darwin-aarch64",
                "glintdiff-v0.2.0-aarch64-apple-darwin.tar.gz",
            ),
        };
        AvailableUpdate {
            version: "0.2.0".to_string(),
            channel: "stable".to_string(),
            sequence: 42,
            target_key: target_key.to_string(),
            download_url: format!(
                "https://github.com/niklasfp/glintdiff/releases/download/v0.2.0/{archive}"
            ),
            release_url: "https://github.com/niklasfp/glintdiff/releases/tag/v0.2.0".to_string(),
            size: 14_820_352,
            sha256: "a".repeat(64),
            upgrade_hint: upgrade_hint(product, "macos", "aarch64", false),
        }
    }

    pub fn available_status(product: UpdateProduct) -> UpdateStatus {
        UpdateStatus::Available(available_update(product))
    }

    /// A check of the stable channel while every release is a prerelease.
    pub fn no_stable_release_status() -> UpdateStatus {
        UpdateStatus::NoStableRelease {
            current_version: "0.1.0-alpha.5".to_string(),
        }
    }

    pub fn ready_to_restart_status() -> UpdateStatus {
        UpdateStatus::ReadyToRestart {
            version: "0.2.0".to_string(),
            release_url: "https://github.com/niklasfp/glintdiff/releases/tag/v0.2.0".to_string(),
        }
    }
}
