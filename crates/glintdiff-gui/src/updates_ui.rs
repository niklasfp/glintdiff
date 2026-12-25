//! Desktop update checks and in-app self-update integration powered by `rune-update` and
//! `glintdiff-core::updates`, chained through [`rune::QuitReason::Update`] consent.
//!
//! Per-OS self-update policy:
//! - **Linux:** in-place self-update via `rune-update`'s unpacked user-install backend
//!   (`glintdiff-gui --install-linux`, `~/.local/bin/glintdiff-gui` symlink) with streaming
//!   Ed25519 + exact-size + SHA-256 verification and atomic swap on restart. Read-only,
//!   distro/package-managed (`.deb`/`.rpm`/Snap/Flatpak/Nix), and `cargo`-built installs fall
//!   back cleanly to the verified release download link.
//! - **macOS:** download-only guided fallback while `GlintDiff.app` is ad-hoc signed (ready to
//!   enable `MacPlatform` once Developer ID signing and notarization are configured; Gatekeeper
//!   and Team ID verification are never bypassed in production builds).
//! - **Windows:** download-only guided fallback while `glintdiff-gui.exe` ships as an unsigned
//!   portable `.zip`.
//!
//! Under the default configuration (`[updates] check = "manual"`), zero network calls occur on
//! startup until the user explicitly triggers a check.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use glintdiff_core::APP_VERSION;
use glintdiff_core::config::{AppConfig, UpdateChannel};
use glintdiff_core::config_paths::ConfigPaths;
use glintdiff_core::updates::{
    self, AutoCheckInputs, AvailableUpdate, InstallCapability, RELEASES_PAGE_URL,
    UpdateCheckRequest, UpdateCheckRun, UpdateProduct, UpdateStatus, should_auto_check,
    trusted_public_keys, upgrade_hint,
};
use rune::{AppHandle, QuitReason, Waker};
use rune_update::config::UpdaterConfig;
use rune_update::machine::View as ServiceView;
use rune_update::model::BuildChannel;
use rune_update::platform::StageStep;
use rune_update::service::{Answer, QuitDecision, QuitRequester, Ticket, UpdaterService};
use rune_update::trust::{MacTeamPolicy, SignatureMode, TrustPolicy, WindowsPublisherPolicy};
#[cfg(any(target_os = "linux", test))]
use rune_update::{
    crypto::{SignatureVerifier, VerificationKey},
    engine::UpdateEngine,
    feed::{Feed, StaticJsonFeed},
    hooks::{ExternalOpen, UpdateHooks},
    store::UpdateStore,
    transport::{HttpRequest, HttpResponse, Transport, TransportError},
};

use crate::{APP_ID, AppState};

/// macOS `CFBundleIdentifier` matching `packaging/macos/Info.plist`.
pub const BUNDLE_ID: &str = "dev.niklasfp.glintdiff";

/// Set by `rune-update` when it runs a staged binary with `--version` before installing it.
const STAGE_PROBE_VARIABLE: &str = "RUNE_STAGE_WARM";

/// The channel this build belongs to, as the updater of an installed build expects to read it.
fn own_build_channel() -> BuildChannel {
    if updates::is_prerelease(APP_VERSION) {
        BuildChannel::Beta
    } else {
        BuildChannel::Stable
    }
}

/// The answer to the updater's version probe: `glintdiff-gui <version> (<channel>)`, compared
/// word for word by the installed build. Everyone else who asks for `--version` gets the commit
/// in the parentheses, from the command line parser.
fn stage_probe_banner(
    mut args: impl Iterator<Item = std::ffi::OsString>,
    probe: Option<&std::ffi::OsStr>,
) -> Option<String> {
    let asked = args.next()? == "--version" && args.next().is_none();
    (asked && probe.is_some_and(|value| value == "1"))
        .then(|| format!("{APP_ID} {APP_VERSION} ({})", own_build_channel().as_str()))
}

/// The release workflow's question to a shipped binary: `glintdiff-gui --check-update-keys
/// <KEYS>` exits 0 only when this build embeds every key of `KEYS`, the public keys the release
/// was built with. The answer is the exit code, so it holds where a window app has no console.
pub(crate) fn check_update_keys_if_asked(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Option<i32> {
    if args.next()? != "--check-update-keys" {
        return None;
    }
    let (Some(expected), None) = (args.next(), args.next()) else {
        eprintln!("usage: glintdiff-gui --check-update-keys <PUBLIC_KEYS>");
        return Some(2);
    };
    Some(
        match updates::check_embedded_keys(&expected.to_string_lossy()) {
            Ok(count) => {
                println!(
                    "{count} release signing public key(s) embedded, every expected one among them"
                );
                0
            }
            Err(err) => {
                eprintln!("{err}");
                1
            }
        },
    )
}

/// Intercepts `--apply-update` and Linux `--install-linux` / `--uninstall-linux` early in `main`
/// before window, login-shell, or storage initialization.
/// Also answers the version probe the installed release's updater runs on a staged binary.
pub fn run_if_asked_early() {
    if let Some(code) = check_update_keys_if_asked(std::env::args_os().skip(1)) {
        std::process::exit(code);
    }
    if let Some(banner) = stage_probe_banner(
        std::env::args_os().skip(1),
        std::env::var_os(STAGE_PROBE_VARIABLE).as_deref(),
    ) {
        println!("{banner}");
        std::process::exit(0);
    }
    #[cfg(target_os = "linux")]
    {
        let updater_cfg = build_updater_config(
            UpdateChannel::Stable,
            false,
            ConfigPaths::resolve().updates_dir().map(Path::to_path_buf),
        );
        let linux_cfg = build_linux_config(&updater_cfg);
        rune_update::linux::run_if_asked_with_config(
            || ConfigPaths::resolve().updates_dir().map(Path::to_path_buf),
            &linux_cfg,
        );
    }
}

/// Builds GlintDiff's `rune-update` [`UpdaterConfig`] with fail-closed `SignatureMode::Required`
/// and monotonic `sequence` rollback protection.
pub fn build_updater_config(
    channel: UpdateChannel,
    auto_check: bool,
    updates_dir: Option<PathBuf>,
) -> UpdaterConfig {
    // The version probe compares a staged binary with this channel, so it is the channel of the
    // releases the feed offers and not the one of the running build: a beta build that follows
    // the stable feed installs a stable build.
    let build_channel = match channel {
        UpdateChannel::Stable => BuildChannel::Stable,
        UpdateChannel::Prerelease => BuildChannel::Beta,
    };
    let mut cfg = UpdaterConfig::new("GlintDiff", APP_VERSION)
        .with_channels(build_channel, channel.key())
        .with_trust(TrustPolicy {
            ed25519_public_keys: trusted_public_keys(),
            signature_mode: SignatureMode::Required,
            enforce_monotonic_sequence: true,
            // Never bypass Gatekeeper / Authenticode in production builds.
            mac_team: MacTeamPolicy::Disabled,
            windows_publisher: WindowsPublisherPolicy::Disabled,
        });
    cfg.app_slug = APP_ID.to_string();
    cfg.bundle_id = BUNDLE_ID.to_string();
    cfg.gui_exe_names = vec![APP_ID.to_string()];
    cfg.excluded_sibling_binaries = vec!["glintdiff".to_string()];
    cfg.auto_check = auto_check;
    cfg.auto_install_on_ready = false;
    cfg.install_on_quit = false;
    cfg.initial_delay = Duration::from_secs(15);
    cfg.check_interval = Duration::from_secs(6 * 3600);
    if let Some(dir) = updates_dir {
        cfg = cfg.with_updates_dir(dir);
    }
    cfg
}

#[cfg(target_os = "linux")]
pub fn build_linux_config(updater: &UpdaterConfig) -> rune_update::linux::LinuxUpdateConfig {
    rune_update::linux::LinuxUpdateConfig::from_updater(updater)
        .with_package_name(APP_ID)
        .with_wm_class(APP_ID)
        .with_url_scheme("glintdiff")
        .with_stage_root_prefix(APP_ID)
        .with_version_banner_prefix(APP_ID)
}

/// Inspects the running executable and platform signing policy to decide whether in-place
/// self-update is permitted or whether GlintDiff falls back cleanly to a guided download link.
pub fn detect_install_capability(exe: Option<&Path>) -> InstallCapability {
    if cfg!(debug_assertions) {
        return InstallCapability::DownloadOnly {
            reason: "Local debug/cargo builds never self-replace.".to_string(),
        };
    }
    if let Some(path) = exe
        && is_cargo_or_build_tree_exe(path)
    {
        return InstallCapability::DownloadOnly {
            reason: "Cargo-built installs update from source or GitHub Releases.".to_string(),
        };
    }

    #[cfg(target_os = "linux")]
    {
        let Some(path) = exe else {
            return InstallCapability::DownloadOnly {
                reason: "Executable path could not be resolved.".to_string(),
            };
        };
        if rune_update::linux::detect::is_externally_managed(path) {
            return InstallCapability::DownloadOnly {
                reason: "Package-managed Linux installs update through their package manager."
                    .to_string(),
            };
        }
        let updater_cfg = build_updater_config(UpdateChannel::Stable, false, None);
        let linux_cfg = build_linux_config(&updater_cfg);
        match rune_update::linux::detect_install(path, &linux_cfg) {
            Some(rune_update::linux::InstallKind::UnpackedInPlace { .. }) => {
                InstallCapability::InPlace
            }
            Some(rune_update::linux::InstallKind::Deb | rune_update::linux::InstallKind::Rpm) => {
                InstallCapability::DownloadOnly {
                    reason: "Distro-packaged Linux installs update through the release archive."
                        .to_string(),
                }
            }
            _ => InstallCapability::DownloadOnly {
                reason: "Install with glintdiff-gui --install-linux for in-app updates, or download from GitHub Releases.".to_string(),
            },
        }
    }

    #[cfg(target_os = "macos")]
    {
        InstallCapability::DownloadOnly {
            reason: "Ad-hoc signed macOS bundles update via GitHub Releases or install.sh."
                .to_string(),
        }
    }

    #[cfg(target_os = "windows")]
    {
        InstallCapability::DownloadOnly {
            reason: "Portable unsigned Windows builds update via GitHub Releases.".to_string(),
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        InstallCapability::DownloadOnly {
            reason: "In-app self-update is unavailable on this platform.".to_string(),
        }
    }
}

fn is_cargo_or_build_tree_exe(exe: &Path) -> bool {
    let text = exe.to_string_lossy();
    text.contains("/.cargo/bin/")
        || text.contains("\\.cargo\\bin\\")
        || text.contains("/target/debug/")
        || text.contains("/target/release/")
        || text.contains("/target/local-release/")
        || text.contains("\\target\\debug\\")
        || text.contains("\\target\\release\\")
        || text.contains("\\target\\local-release\\")
}

/// Host hooks supplied to `rune-update`'s [`UpdaterService`].
#[cfg(any(target_os = "linux", test))]
pub(crate) struct GlintDiffUpdateHooks;

#[cfg(any(target_os = "linux", test))]
impl UpdateHooks for GlintDiffUpdateHooks {
    fn open_external_url(&self, url: &str) -> Result<ExternalOpen, String> {
        self.preflight_external_url(url)?;
        let (program, args) = glintdiff_core::references::open_url_command(url)
            .ok_or_else(|| format!("refusing disallowed URL: {url}"))?;
        std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map(|_| ExternalOpen::Handled)
            .map_err(|e| format!("could not open {url}: {e}"))
    }
}

/// The requests of `rune-update`, sent by `glintdiff-core` under the rules of its own update
/// checks: HTTPS only, across redirects too. The client is made for the first request, so a
/// window that never checks for updates has none.
#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
pub(crate) struct CoreTransport {
    http: std::sync::OnceLock<Result<updates::UpdateHttp, updates::UpdateError>>,
}

/// For a request that names no timeout; the engine names one for each of its own.
#[cfg(any(target_os = "linux", test))]
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

#[cfg(any(target_os = "linux", test))]
impl Transport for CoreTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let failed = |err: updates::UpdateError| match err.kind {
            updates::UpdateErrorKind::Verification => TransportError::Policy(err.message),
            _ => TransportError::Network(err.message),
        };
        let http = self.http.get_or_init(updates::UpdateHttp::new);
        let answer = http
            .as_ref()
            .map_err(|err| failed(err.clone()))?
            .get(
                &req.url,
                &req.headers,
                req.timeout.unwrap_or(REQUEST_TIMEOUT),
            )
            .map_err(failed)?;
        Ok(HttpResponse {
            status: answer.status,
            headers: answer.headers,
            body: answer.body,
        })
    }
}

/// The signature check of `glintdiff-core`, for `rune-update`: the desktop app takes an update on
/// the word of the same code as `glintdiff update` and the release workflow.
#[cfg(any(target_os = "linux", test))]
struct CoreSignatureVerifier;

#[cfg(any(target_os = "linux", test))]
impl SignatureVerifier for CoreSignatureVerifier {
    fn verify(
        &self,
        allowed_keys: &[VerificationKey],
        message: &[u8],
        signature: &str,
    ) -> Result<(), rune_update::model::UpdateError> {
        let keys: Vec<[u8; 32]> = allowed_keys
            .iter()
            .filter_map(|key| key.bytes().try_into().ok())
            .collect();
        updates::verify_signature_strict(&keys, message, signature)
            .map_err(|err| rune_update::model::UpdateError::verification(err.message))
    }
}

/// The engine of the in-place updater: requests and signature checks are `glintdiff-core`'s.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn update_engine(
    config: UpdaterConfig,
    feed: Arc<dyn Feed>,
    store: Arc<dyn UpdateStore>,
) -> UpdateEngine {
    UpdateEngine::new(config, feed, Arc::new(CoreTransport::default()), store)
        .with_signature_verifier(Arc::new(CoreSignatureVerifier))
}

/// Builds a [`QuitRequester`] that routes `rune-update`'s `Effect::AskQuit` through Rune's
/// `AppHandle::request_quit_then(QuitReason::Update, ...)` so [`crate::quit_ui::on_quit_request`]
/// protects every unsaved comment/reply/settings draft and active assistant turn before restart.
pub fn quit_requester_for_handle(handle: AppHandle<AppState>) -> QuitRequester {
    Arc::new(move |_attempt, reply| {
        handle.request_quit_then(QuitReason::Update, move |approved| {
            let decision = if approved {
                QuitDecision::Approved
            } else {
                QuitDecision::Cancelled
            };
            reply(decision);
        });
    })
}

/// The stable release manifest as the in-place updater reads it, pinned to this app, artifact and
/// channel, so that a manifest signed for anything else is refused.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn stable_feed(manifest_url: impl Into<String>) -> StaticJsonFeed {
    StaticJsonFeed::new(manifest_url).with_expected_identity(
        updates::APP_NAME,
        updates::ARTIFACT_NAME,
        UpdateChannel::Stable.key(),
    )
}

/// Which of the two checkers [`GuiUpdater::status`] shows. The other one never writes to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusSource {
    /// The check of `glintdiff-core`, which only reports a release.
    Core,
    /// `rune-update`, which also downloads, stages and installs stable releases.
    Service,
}

/// Desktop updater controller held on [`AppState`].
pub struct GuiUpdater {
    pub capability: InstallCapability,
    pub status: UpdateStatus,
    source: StatusSource,
    /// The channel `status` is about: of the saved settings, or of the last check asked for.
    channel: UpdateChannel,
    /// The saved channel, while an update that is restarting keeps the status on the other one.
    channel_after_restart: Option<UpdateChannel>,
    /// Where a check that moves from the service to the core keeps its sequence marks.
    state_file: Option<PathBuf>,
    check_seq: u64,
    check_run: Option<UpdateCheckRun>,
    service: Option<UpdaterService>,
    service_revision: u64,
    service_progress_revision: u64,
    active_check_ticket: Option<Ticket>,
    active_install_ticket: Option<Ticket>,
    app_handle: Option<AppHandle<AppState>>,
    /// Shared with a check on its way, which can start before the window has its waker.
    waker: Arc<Mutex<Option<Waker>>>,
    /// Set to `true` when `UpdaterService` completed handoff and asked the host to exit.
    handoff_quit_requested: bool,
    /// The restart for an update that was asked for did not go through. Taken by the window,
    /// whose answer to the quit question was for that restart.
    restart_called_off: bool,
}

impl Default for GuiUpdater {
    fn default() -> Self {
        Self {
            capability: InstallCapability::DownloadOnly {
                reason: "Download updates from GitHub Releases.".to_string(),
            },
            status: UpdateStatus::Idle,
            source: StatusSource::Core,
            channel: UpdateChannel::Stable,
            channel_after_restart: None,
            state_file: None,
            check_seq: 0,
            check_run: None,
            service: None,
            service_revision: 0,
            service_progress_revision: 0,
            active_check_ticket: None,
            active_install_ticket: None,
            app_handle: None,
            waker: Arc::default(),
            handoff_quit_requested: false,
            restart_called_off: false,
        }
    }
}

impl GuiUpdater {
    /// Initializes the desktop updater for a live window (never called for headless renders or
    /// `--mcp`). Under default `[updates] check = "manual"`, this makes zero network requests.
    pub fn init_window(
        &mut self,
        handle: AppHandle<AppState>,
        config: &AppConfig,
        paths: &ConfigPaths,
    ) {
        self.app_handle = Some(handle.clone());
        let exe = std::env::current_exe().ok();
        self.capability = detect_install_capability(exe.as_deref());

        let auto_allowed = should_auto_check(AutoCheckInputs::for_process(
            config.updates.check,
            false,
            false,
        ));

        self.channel = config.updates.channel;

        // On Linux unpacked user installs with embedded keys, start `rune-update`'s
        // `UpdaterService` for verified in-place download, staging, and swap. It follows the
        // stable feed only, and stays idle while the settings name the prerelease channel.
        #[cfg(target_os = "linux")]
        if self.capability.is_in_place()
            && !trusted_public_keys().is_empty()
            && let Some(exe_path) = exe
        {
            let updates_dir = paths.updates_dir().map(Path::to_path_buf);
            let updater_cfg = build_updater_config(
                UpdateChannel::Stable,
                auto_allowed && self.channel == UpdateChannel::Stable,
                updates_dir.clone(),
            );
            let linux_cfg = build_linux_config(&updater_cfg);
            let store: Arc<dyn UpdateStore> = updates_dir
                .as_ref()
                .map(|dir| {
                    Arc::new(rune_update::store::FileUpdateStore::new(
                        dir.join("store.json"),
                    )) as Arc<dyn UpdateStore>
                })
                .unwrap_or_else(|| Arc::new(rune_update::store::MemoryUpdateStore::default()));
            let hooks: Arc<dyn UpdateHooks> = Arc::new(GlintDiffUpdateHooks);
            let feed: Arc<dyn Feed> = Arc::new(stable_feed(format!(
                "{}/releases/latest/download/latest.json",
                updates::DEFAULT_WEB_BASE
            )));
            let make_store = Arc::clone(&store);
            let make_hooks = Arc::clone(&hooks);
            let make_platform: rune_update::service::MakePlatform = Box::new(move || {
                let engine = update_engine(linux_cfg.updater.clone(), feed, make_store);
                rune_update::linux::Linux::with_engine(
                    &exe_path,
                    linux_cfg,
                    Arc::new(engine),
                    make_hooks,
                )
                .map(|p| Arc::new(p) as Arc<dyn rune_update::platform::Platform>)
            });
            let service = UpdaterService::start(
                &updater_cfg,
                make_platform,
                Some(store),
                Some(hooks),
                Some(quit_requester_for_handle(handle)),
                self.current_waker(),
            );
            self.service = Some(service);
            if self.channel == UpdateChannel::Stable {
                self.source = StatusSource::Service;
                return;
            }
        }

        // Download-only fallback path (macOS, Windows, non-unpacked Linux, or prerelease channel):
        // zero network calls on startup unless `[updates] check = "auto"` is explicitly enabled on
        // an interactive non-CI release build.
        if auto_allowed {
            self.start_core_check(
                config.updates.channel,
                paths.updates_state_file().map(Path::to_path_buf),
            );
        }
    }

    /// Registers the window's Rune [`Waker`] so off-UI checks and `rune-update` progress wake
    /// the frame loop immediately.
    pub fn set_waker(&mut self, waker: Waker) {
        if let Some(service) = &self.service {
            service.add_waker(waker.clone());
        }
        // A check that started before the window had a waker may have answered already.
        if self.check_run.is_some() {
            waker();
        }
        if let Ok(mut slot) = self.waker.lock() {
            *slot = Some(waker);
        }
    }

    #[cfg(target_os = "linux")]
    fn current_waker(&self) -> Option<Waker> {
        self.waker.lock().ok().and_then(|slot| slot.clone())
    }

    /// Injects a custom [`UpdaterService`] (used by offline loopback integration tests to exercise
    /// the full check -> download -> verify -> stage -> `QuitReason::Update` -> handoff flow).
    pub fn attach_service(
        &mut self,
        service: UpdaterService,
        capability: InstallCapability,
        app_handle: Option<AppHandle<AppState>>,
    ) {
        self.capability = capability;
        self.service = Some(service);
        self.source = StatusSource::Service;
        self.service_revision = 0;
        self.service_progress_revision = 0;
        self.active_check_ticket = None;
        self.active_install_ticket = None;
        self.app_handle = app_handle;
        self.handoff_quit_requested = false;
    }

    #[cfg(test)]
    pub(crate) fn restart_called_off_for_tests(&mut self) {
        self.restart_called_off = true;
    }

    /// Triggers an explicit user-requested update check.
    pub fn check_now(&mut self, channel: UpdateChannel, state_file: Option<PathBuf>) {
        if self.status.is_busy() {
            return;
        }
        self.channel = channel;
        if channel == UpdateChannel::Stable
            && let Some(service) = &mut self.service
        {
            self.state_file = state_file;
            let ticket = service.check();
            self.active_check_ticket = Some(ticket);
            self.source = StatusSource::Service;
            self.status = UpdateStatus::Checking;
            return;
        }
        self.start_core_check(channel, state_file);
    }

    fn start_core_check(&mut self, channel: UpdateChannel, state_file: Option<PathBuf>) {
        self.run_core_check(UpdateCheckRequest::for_current(
            UpdateProduct::Gui,
            channel,
            // Only the service installs a release, and it never shows through this check.
            false,
            state_file,
        ));
    }

    /// Runs `req` off the UI thread and shows its answer.
    pub(crate) fn run_core_check(&mut self, req: UpdateCheckRequest) {
        self.check_seq += 1;
        let seq = self.check_seq;
        self.channel = req.channel;
        self.source = StatusSource::Core;
        self.status = UpdateStatus::Checking;
        let waker = Arc::clone(&self.waker);
        let notify = Box::new(move || {
            let wake = waker.lock().ok().and_then(|slot| slot.clone());
            if let Some(wake) = wake {
                wake();
            }
        });
        self.check_run = Some(UpdateCheckRun::start(seq, req, Some(notify)));
    }

    /// Initiates restart-to-update on a verified staged bundle, routing through
    /// [`QuitReason::Update`] consent before touching disk or spawning `--apply-update`.
    pub fn restart_to_update(&mut self) -> bool {
        let Some(service) = &mut self.service else {
            return false;
        };
        if !matches!(self.status, UpdateStatus::ReadyToRestart { .. }) {
            return false;
        }
        let ticket = service.install();
        self.active_install_ticket = Some(ticket);
        true
    }

    /// True once `UpdaterService` has spawned the out-of-process handoff and requested exit.
    pub fn handoff_quit_requested(&self) -> bool {
        self.handoff_quit_requested
    }

    /// Exposes the underlying [`UpdaterService`] for offline integration tests.
    pub fn service_mut(&mut self) -> Option<&mut UpdaterService> {
        self.service.as_mut()
    }

    /// Follows the saved settings: which channel is looked at, and whether the live
    /// [`UpdaterService`] checks by itself. A release found on another channel is no longer
    /// shown, and the answer of a check still on its way there is dropped.
    pub fn sync_config(&mut self, config: &AppConfig) {
        let channel = config.updates.channel;
        if matches!(self.status, UpdateStatus::Restarting { .. }) {
            self.channel_after_restart = Some(channel);
        } else {
            self.follow_channel(channel);
        }
        if let Some(service) = &mut self.service {
            let auto_allowed = should_auto_check(AutoCheckInputs::for_process(
                config.updates.check,
                false,
                false,
            ));
            service.set_auto_check_enabled(auto_allowed && channel == UpdateChannel::Stable);
        }
    }

    fn follow_channel(&mut self, channel: UpdateChannel) {
        self.channel_after_restart = None;
        if channel == self.channel {
            return;
        }
        self.channel = channel;
        self.check_run = None;
        self.status = UpdateStatus::Idle;
        self.source = match channel {
            UpdateChannel::Stable if self.service.is_some() => StatusSource::Service,
            _ => StatusSource::Core,
        };
        self.service_revision = u64::MAX;
    }

    /// Cleanly disposes the updater service during application quit.
    pub fn quitting(&mut self) {
        self.check_run = None;
        if let Some(service) = &mut self.service {
            service.quitting();
        }
    }

    /// Polls background update checks and `rune-update` [`UpdaterService`] progress/completions.
    /// Returns `true` when UI state changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        let mut service_cannot_check = false;

        if let Some(ev) = self.check_run.as_ref().and_then(|run| run.try_recv()) {
            self.check_run = None;
            if ev.seq == self.check_seq {
                self.status = match ev.result {
                    Ok(outcome) => UpdateStatus::from_outcome(outcome),
                    Err(err) => UpdateStatus::Error {
                        message: err.message,
                    },
                };
                changed = true;
            }
        }

        if let Some(service) = &mut self.service {
            service.poll();
            if service.take_handoff_quit() {
                self.handoff_quit_requested = true;
                if let Some(handle) = &self.app_handle {
                    handle.quit();
                }
                changed = true;
            }

            if let Some(ticket) = self.active_check_ticket
                && let Some(Answer::Checked(_view)) = service.take_answer(ticket)
            {
                self.active_check_ticket = None;
                // The answer can be the state the service was in before the check, under a
                // revision that was shown already.
                self.service_revision = u64::MAX;
                service_cannot_check = self.source == StatusSource::Service
                    && matches!(service.snapshot().state, ServiceView::Disabled);
                changed = true;
            }

            if let Some(ticket) = self.active_install_ticket
                && let Some(Answer::Installed(res)) = service.take_answer(ticket)
            {
                self.active_install_ticket = None;
                if let Err(msg) = res {
                    self.restart_called_off = true;
                    // Release any approved Rune handoff latch if the out-of-process handoff failed
                    // before requesting app exit.
                    if !self.handoff_quit_requested
                        && let Some(handle) = &self.app_handle
                    {
                        handle.cancel_quit();
                    }
                    // Cancelled quit consent returns cleanly to `Ready`; keep Ready state if
                    // the service still reports `View::Ready`.
                    if !matches!(service.snapshot().state, ServiceView::Ready(_)) {
                        self.status = UpdateStatus::Error { message: msg };
                    }
                }
                changed = true;
            }

            let rev = service.revision();
            let prog_rev = service.progress_revision();
            if self.source == StatusSource::Service
                && (rev != self.service_revision || prog_rev != self.service_progress_revision)
            {
                self.service_revision = rev;
                self.service_progress_revision = prog_rev;
                let snap = service.snapshot();
                let next_status = map_service_snapshot(snap);
                if next_status != self.status {
                    self.status = next_status;
                    changed = true;
                }
            }
        }

        // A service that could not start answers a check without looking. The core can still say
        // whether there is a release.
        if service_cannot_check {
            let state_file = self.state_file.clone();
            self.start_core_check(UpdateChannel::Stable, state_file);
        }

        // A restart the reviewer called off: the status follows the saved channel again.
        if !matches!(self.status, UpdateStatus::Restarting { .. })
            && let Some(channel) = self.channel_after_restart.take()
        {
            self.follow_channel(channel);
            changed = true;
        }

        changed
    }
}

/// Whether the in-app updater's failure is GitHub's 404 for the newest stable release's
/// manifest, which is what the stable channel gets while every release is a prerelease. The core
/// check says the same as an answer, not a failure; `rune-update` only has the sentence, which
/// its `feed/mod.rs` writes for any status but 200 and 304. Should its wording change, the 404
/// shows as an error again, and the test of the in-app updater fails.
fn no_stable_release(channel: &str, message: &str) -> bool {
    channel == UpdateChannel::Stable.key()
        && message.starts_with("manifest fetch failed with HTTP status 404")
}

fn map_service_snapshot(snap: &rune_update::service::Snapshot) -> UpdateStatus {
    match &snap.state {
        ServiceView::Starting | ServiceView::Disabled | ServiceView::Idle => UpdateStatus::Idle,
        ServiceView::Checking => UpdateStatus::Checking,
        ServiceView::Downloading(version) => match snap.progress {
            Some(p) if p.step == StageStep::Verifying => UpdateStatus::Verifying {
                version: version.clone(),
            },
            Some(p) => UpdateStatus::Downloading {
                version: version.clone(),
                downloaded: p.downloaded,
                total: (p.total > 0).then_some(p.total),
            },
            None => UpdateStatus::Downloading {
                version: version.clone(),
                downloaded: 0,
                total: None,
            },
        },
        ServiceView::UpToDate => UpdateStatus::UpToDate {
            current_version: snap.version.clone(),
        },
        ServiceView::Installed(version) | ServiceView::Ready(version) => {
            UpdateStatus::ReadyToRestart {
                version: version.clone(),
                release_url: updates::state::release_page_url(updates::DEFAULT_WEB_BASE, version),
            }
        }
        ServiceView::DownloadRequired(version) => UpdateStatus::Available(AvailableUpdate {
            version: version.clone(),
            channel: snap.channel.clone(),
            sequence: 0,
            target_key: String::new(),
            download_url: updates::state::release_page_url(updates::DEFAULT_WEB_BASE, version),
            release_url: updates::state::release_page_url(updates::DEFAULT_WEB_BASE, version),
            size: 0,
            sha256: String::new(),
            upgrade_hint: upgrade_hint(
                UpdateProduct::Gui,
                std::env::consts::OS,
                std::env::consts::ARCH,
                false,
            ),
        }),
        ServiceView::Installing(version) => UpdateStatus::Restarting {
            version: version.clone(),
        },
        ServiceView::Error(message) if no_stable_release(&snap.channel, message) => {
            UpdateStatus::NoStableRelease {
                current_version: snap.version.clone(),
            }
        }
        ServiceView::Error(message) => UpdateStatus::Error {
            message: message.clone(),
        },
    }
}

impl AppState {
    /// Starts the desktop updater for a live window (never runs in headless renders or `--mcp`).
    pub fn with_desktop_updater(mut self, handle: AppHandle<AppState>) -> Self {
        self.updates
            .init_window(handle, &self.app_config, &self.config_paths);
        self
    }

    /// Hands Rune's window waker to the desktop updater.
    pub fn set_updater_waker(&mut self, waker: Waker) {
        self.updates.set_waker(waker);
    }

    /// Explicitly checks for a newer signed release off the UI thread.
    pub fn check_for_updates(&mut self) {
        let channel = self.app_config.updates.channel;
        let state_file = self
            .config_paths
            .updates_state_file()
            .map(Path::to_path_buf);
        self.updates.check_now(channel, state_file);
        self.say_update_status();
    }

    /// Says how the update check stands.
    fn say_update_status(&mut self) {
        let status = &self.updates.status;
        let said = status.status_line();
        self.say_outcome(match status {
            UpdateStatus::Error { .. } => Err(said),
            _ => Ok(said),
        });
    }

    /// Requests restart-to-update on a verified staged update, chaining through
    /// [`QuitReason::Update`] consent.
    pub fn restart_to_update(&mut self) {
        if self.updates.restart_to_update() {
            self.say_update_status();
        }
    }

    /// Polls background update checks and `rune-update` service state.
    pub fn poll_updates(&mut self) -> bool {
        let prev_status = self.updates.status.clone();
        let changed = self.updates.poll();
        if std::mem::take(&mut self.updates.restart_called_off) {
            // What was agreed to for this restart is asked again for the next one.
            self.quit_answer = None;
        }
        if changed && self.updates.status != prev_status {
            match &self.updates.status {
                UpdateStatus::Available(_)
                | UpdateStatus::ReadyToRestart { .. }
                | UpdateStatus::UpToDate { .. }
                | UpdateStatus::NoStableRelease { .. }
                | UpdateStatus::Error { .. } => {
                    self.say_update_status();
                }
                _ => {}
            }
        }
        changed
    }

    /// Cleanly disposes the desktop updater when the app quits.
    pub fn quitting_updater(&mut self) {
        self.updates.quitting();
    }

    /// Release page URL to open when the user clicks "Open release page".
    pub fn update_release_url(&self) -> String {
        self.updates
            .status
            .release_url()
            .unwrap_or(RELEASES_PAGE_URL)
            .to_string()
    }
}
