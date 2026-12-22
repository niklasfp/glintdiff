//! Cryptographically verified release update checks, canonical Ed25519 manifest signing and
//! verification, monotonic `sequence` anti-rollback protection, and frontend-neutral update
//! status wording shared by `glintdiff` (CLI + TUI) and `glintdiff-gui`.
//!
//! # Privacy & offline-first invariant
//!
//! Update checks are **manual by default** (`[updates] check = "manual"`): zero network calls
//! occur on startup until the user explicitly requests a check or opts into `[updates] check =
//! "auto"`. Even when `"auto"` is configured, background checks are suppressed in headless runs,
//! `--mcp`, CI environments, and local debug/dev builds.
//!
//! # Wire compatibility with `rune-update`
//!
//! Manifests use `rune-update`'s canonical `schema: 1` JSON format and 10-field NUL-delimited
//! `rune-update-v1` Ed25519 signing tuples so the same `latest.json` serves both `glintdiff`
//! (CLI/TUI) and `glintdiff-gui` (`rune-update` desktop self-updater).

pub mod fetch;
pub mod manifest;
pub mod run;
pub mod state;
pub mod trust;

use std::fmt;

pub use fetch::{
    UpdateCheckRequest, UpdateEndpoints, UpdateHttp, UpdateResponse, check_for_updates,
};
pub use manifest::{
    ManifestBuildInput, ManifestTarget, ReleaseManifest, ReleaseSpec, TargetBuildInput,
    allowed_update_url, build_and_sign_manifest, collect_release_targets, compare_semver,
    hash_file_sha256, is_loopback_http, is_prerelease, parse_manifest,
    target_key_for_release_asset, target_signing_message, verify_manifest_assets,
};
pub use run::{UpdateCheckEvent, UpdateCheckRun};
pub use state::{
    AutoCheckInputs, AvailableUpdate, InstallCapability, NO_STABLE_RELEASE,
    NO_STABLE_RELEASE_APP_HINT, NO_STABLE_RELEASE_CLI_HINT, UpdateCheckOutcome, UpdateStateFile,
    UpdateStatus, diagnostics_value, install_mode_label, privacy_note, sample, should_auto_check,
    upgrade_hint,
};
pub use trust::{
    PUBLIC_KEYS_ENV, SIGNING_DOMAIN, SequenceState, TRUSTED_PUBLIC_KEYS_BASE64, TargetSigningMeta,
    UpdateTrustPolicy, check_embedded_keys, check_monotonic_sequence, decode_key_base64,
    encode_base64, generate_keypair_seed, parse_public_keys, public_key_from_secret, sign_target,
    trusted_public_keys, verify_manifest_all_targets, verify_signature_strict,
};

/// Canonical application identifier inside `schema: 1` release manifests.
pub const APP_NAME: &str = "glintdiff";

/// Canonical artifact identifier inside `schema: 1` release manifests.
pub const ARTIFACT_NAME: &str = "glintdiff";

/// Hard upper bound on any fetched release manifest (256 KiB, matching `rune-update`).
pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;

/// Default GitHub web base for zero-rate-limit `releases/latest/download/latest.json` fetches.
pub const DEFAULT_WEB_BASE: &str = "https://github.com/niklasfp/glintdiff";

/// Default GitHub REST API base used only when checking the prerelease channel.
pub const DEFAULT_API_BASE: &str = "https://api.github.com/repos/niklasfp/glintdiff";

/// Default latest releases page URL shown in manual upgrade instructions.
pub const RELEASES_PAGE_URL: &str = "https://github.com/niklasfp/glintdiff/releases/latest";

/// Which GlintDiff binary is checking for updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UpdateProduct {
    /// Terminal UI / CLI / MCP binary (`glintdiff`).
    Cli,
    /// Native desktop application (`glintdiff-gui`).
    Gui,
}

impl UpdateProduct {
    /// Preferred target keys in `latest.json` for `(self, os, arch)`, in descending preference.
    pub fn preferred_targets(self, os: &str, arch: &str) -> Vec<&'static str> {
        match (self, os, arch) {
            (Self::Gui, "macos", "aarch64") => vec!["darwin-aarch64"],
            (Self::Gui, "macos", "x86_64") => vec!["darwin-x86_64"],
            (Self::Gui, "linux", "x86_64") => vec!["linux-x86_64-zst", "linux-x86_64"],
            (Self::Gui, "linux", "aarch64") => vec!["linux-aarch64-zst", "linux-aarch64"],
            (Self::Gui, "windows", "x86_64") => vec!["windows-x86_64"],
            (Self::Gui, "windows", "aarch64") => vec!["windows-aarch64"],
            (Self::Cli, "macos", "aarch64") => vec!["cli-darwin-aarch64"],
            (Self::Cli, "macos", "x86_64") => vec!["cli-darwin-x86_64"],
            (Self::Cli, "linux", "x86_64") => vec!["cli-linux-x86_64"],
            (Self::Cli, "linux", "aarch64") => vec!["cli-linux-aarch64"],
            (Self::Cli, "windows", "x86_64") => vec!["cli-windows-x86_64"],
            (Self::Cli, "windows", "aarch64") => vec!["cli-windows-aarch64"],
            _ => Vec::new(),
        }
    }

    /// Preferred target keys for the compile-time host OS and architecture.
    pub fn current_targets(self) -> Vec<&'static str> {
        self.preferred_targets(std::env::consts::OS, std::env::consts::ARCH)
    }

    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::Cli => "glintdiff",
            Self::Gui => "glintdiff-gui",
        }
    }
}

/// Classification of an update check or manifest verification failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateErrorKind {
    /// Network offline, DNS failure, timeout, or HTTP server error.
    Network,
    /// Malformed JSON, wrong schema version, or invalid manifest fields.
    Format,
    /// Missing/invalid Ed25519 signature, wrong app/artifact/channel, or insecure URL.
    Verification,
    /// Manifest `sequence` is strictly lower than the persisted high-water mark.
    DowngradeRejected { current: u64, offered: u64 },
    /// Same `sequence` observed with a different cryptographic digest.
    EquivocationRejected { sequence: u64 },
    /// No embedded public key or unsupported platform target.
    Unsupported,
    /// File I/O error reading or writing local update state.
    Io,
}

/// Error returned by update manifest parsing, signing, verification, and remote checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateError {
    pub kind: UpdateErrorKind,
    pub message: String,
}

impl UpdateError {
    pub fn network(msg: impl Into<String>) -> Self {
        Self {
            kind: UpdateErrorKind::Network,
            message: msg.into(),
        }
    }

    pub fn format(msg: impl Into<String>) -> Self {
        Self {
            kind: UpdateErrorKind::Format,
            message: msg.into(),
        }
    }

    pub fn verification(msg: impl Into<String>) -> Self {
        Self {
            kind: UpdateErrorKind::Verification,
            message: msg.into(),
        }
    }

    pub fn downgrade(current: u64, offered: u64) -> Self {
        Self {
            kind: UpdateErrorKind::DowngradeRejected { current, offered },
            message: format!(
                "Update rejected: release sequence {offered} is older than previously verified sequence {current}."
            ),
        }
    }

    pub fn equivocation(sequence: u64) -> Self {
        Self {
            kind: UpdateErrorKind::EquivocationRejected { sequence },
            message: format!(
                "Update rejected: release sequence {sequence} was signed with a different checksum."
            ),
        }
    }

    pub fn unsupported(msg: impl Into<String>) -> Self {
        Self {
            kind: UpdateErrorKind::Unsupported,
            message: msg.into(),
        }
    }

    pub fn io(msg: impl Into<String>) -> Self {
        Self {
            kind: UpdateErrorKind::Io,
            message: msg.into(),
        }
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UpdateError {}

#[cfg(test)]
mod tests;
