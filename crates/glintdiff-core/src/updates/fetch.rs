//! Bounded HTTPS manifest fetching and end-to-end signed update checking.
//!
//! - `UpdateChannel::Stable` fetches `{web_base}/releases/latest/download/latest.json` directly
//!   (zero GitHub API rate-limit usage) and refuses prerelease manifests/versions.
//! - `UpdateChannel::Prerelease` queries `{api_base}/releases?per_page=10`, selects the newest
//!   non-draft release attaching `latest.json`, and accepts both stable and prerelease builds.
//! - Enforces HTTPS-only redirects (up to 5 hops; debug/test loopback HTTP allowed without
//!   HTTPS downgrade), a hard `256 KiB` manifest cap, request timeouts, strict Ed25519 signature
//!   verification, and monotonic `sequence` anti-rollback protection.
//! - [`UpdateHttp`] hands the same client and the same rules to the desktop app's in-place
//!   updater, which reads the manifest and streams the archive itself.

use std::cmp::Ordering;
use std::io::{self, Read};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use reqwest::blocking::{Client, Response};
use reqwest::header::{
    AUTHORIZATION, COOKIE, HeaderMap, HeaderName, HeaderValue, LOCATION, PROXY_AUTHORIZATION,
};
use reqwest::redirect::Policy;
use serde_json::Value;

use crate::APP_VERSION;
use crate::config::UpdateChannel;

use super::manifest::{
    allowed_update_url, compare_semver, is_loopback_http, is_prerelease, parse_manifest,
    resolve_asset_url,
};
use super::state::{
    AvailableUpdate, UpdateCheckOutcome, UpdateStateFile, release_page_url, upgrade_hint,
};
use super::trust::{SequenceState, TargetSigningMeta, UpdateTrustPolicy};
use super::{DEFAULT_API_BASE, DEFAULT_WEB_BASE, MAX_MANIFEST_BYTES, UpdateError, UpdateProduct};

const MAX_REDIRECTS: usize = 5;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a download may wait for the answer, or for the next bytes of it.
const STALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Endpoints queried by an update check (defaults to GitHub Releases; overridable in tests with
/// a local loopback server).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateEndpoints {
    pub web_base: String,
    pub api_base: String,
    pub manifest_asset: String,
}

impl Default for UpdateEndpoints {
    fn default() -> Self {
        Self {
            web_base: DEFAULT_WEB_BASE.to_string(),
            api_base: DEFAULT_API_BASE.to_string(),
            manifest_asset: "latest.json".to_string(),
        }
    }
}

impl UpdateEndpoints {
    /// Zero-rate-limit CDN URL for the latest stable release manifest.
    pub fn latest_manifest_url(&self) -> String {
        format!(
            "{}/releases/latest/download/{}",
            self.web_base.trim_end_matches('/'),
            self.manifest_asset
        )
    }

    /// GitHub REST API listing URL used only for the prerelease channel.
    pub fn releases_api_url(&self) -> String {
        format!(
            "{}/releases?per_page=10",
            self.api_base.trim_end_matches('/')
        )
    }
}

/// Complete parameters for one update check.
#[derive(Clone, Debug)]
pub struct UpdateCheckRequest {
    pub product: UpdateProduct,
    pub current_version: String,
    pub channel: UpdateChannel,
    pub os: String,
    pub arch: String,
    pub can_self_update: bool,
    pub trust: UpdateTrustPolicy,
    pub endpoints: UpdateEndpoints,
    pub state_file: Option<PathBuf>,
    pub timeout: Duration,
}

impl UpdateCheckRequest {
    /// Default request for the running binary using embedded public keys and GitHub Releases.
    pub fn for_current(
        product: UpdateProduct,
        channel: UpdateChannel,
        can_self_update: bool,
        state_file: Option<PathBuf>,
    ) -> Self {
        Self {
            product,
            current_version: APP_VERSION.to_string(),
            channel,
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            can_self_update,
            trust: UpdateTrustPolicy::embedded(),
            endpoints: UpdateEndpoints::default(),
            state_file,
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

/// Performs one bounded, verified update check off the UI thread.
pub fn check_for_updates(req: &UpdateCheckRequest) -> Result<UpdateCheckOutcome, UpdateError> {
    if req.trust.public_keys.is_empty() {
        return Err(UpdateError::unsupported(
            "No release signing public keys are embedded in this build.",
        ));
    }
    let preferred = req.product.preferred_targets(&req.os, &req.arch);
    if preferred.is_empty() {
        return Err(UpdateError::unsupported(format!(
            "No prebuilt {} release target is published for {}/{}.",
            req.product.binary_name(),
            req.os,
            req.arch
        )));
    }

    let client = build_client(req.timeout)?;
    let manifest_url = match req.channel {
        UpdateChannel::Stable => req.endpoints.latest_manifest_url(),
        UpdateChannel::Prerelease => discover_prerelease_manifest_url(&client, &req.endpoints)?,
    };

    let body = match req.channel {
        // GitHub answers 404 for the newest stable release's manifest while every release is a
        // prerelease. That is no failure: the stable channel has nothing to offer yet. A stable
        // release published without `latest.json` would answer the same, but the release
        // workflow attaches one to every release it publishes.
        UpdateChannel::Stable => {
            match fetch_bounded(&client, &manifest_url, MAX_MANIFEST_BYTES, &[])? {
                Some(body) => body,
                None => {
                    return Ok(UpdateCheckOutcome::NoStableRelease {
                        current_version: req.current_version.clone(),
                    });
                }
            }
        }
        UpdateChannel::Prerelease => {
            fetch_text_bounded(&client, &manifest_url, MAX_MANIFEST_BYTES, &[])?
        }
    };
    let manifest = parse_manifest(&body, &manifest_url)?;

    // Enforce channel policy strictly: Stable never accepts prerelease manifests or versions.
    match req.channel {
        UpdateChannel::Stable => {
            if manifest.channel != "stable" || is_prerelease(&manifest.release.version) {
                return Err(UpdateError::verification(format!(
                    "manifest channel '{}' / version '{}' is not a stable release",
                    manifest.channel, manifest.release.version
                )));
            }
        }
        UpdateChannel::Prerelease => {
            if manifest.channel != "stable" && manifest.channel != "prerelease" {
                return Err(UpdateError::verification(format!(
                    "unexpected manifest channel '{}'",
                    manifest.channel
                )));
            }
        }
    }

    let (target_key, target) = preferred
        .iter()
        .find_map(|key| {
            manifest
                .release
                .targets
                .get(*key)
                .map(|t| ((*key).to_string(), t))
        })
        .ok_or_else(|| {
            UpdateError::unsupported(format!(
                "Release v{} does not include a prebuilt target for {}/{}.",
                manifest.release.version, req.os, req.arch
            ))
        })?;

    let mut persisted = req
        .state_file
        .as_deref()
        .map(UpdateStateFile::load)
        .unwrap_or_default();
    let prev_seq: Option<&SequenceState> = persisted.get_sequence(&manifest.channel, &target_key);

    let next_seq = req.trust.verify_target(
        TargetSigningMeta {
            app: &manifest.app,
            artifact: &manifest.artifact,
            channel: &manifest.channel,
            sequence: manifest.sequence,
            version: &manifest.release.version,
            target_key: &target_key,
            size: target.size,
            sha256: &target.sha256,
        },
        target.signature.as_deref(),
        prev_seq,
    )?;

    // Pin download_url to the expected release asset path for the signed version so an unsigned
    // `target.url` field can never redirect the user to an arbitrary host or release.
    let download_url = validate_release_download_url(
        &req.endpoints.web_base,
        &manifest.release.version,
        &target.url,
    )?;

    // Persist sequence high-water mark ONLY AFTER cryptographic verification succeeded; fail closed
    // if anti-rollback state cannot be saved to disk.
    if let (Some(seq), Some(path)) = (next_seq, req.state_file.as_deref()) {
        persisted.set_sequence(&manifest.channel, &target_key, seq);
        persisted.save(path)?;
    }

    let newer = matches!(
        compare_semver(&manifest.release.version, &req.current_version),
        Some(Ordering::Greater)
    );
    if !newer {
        return Ok(UpdateCheckOutcome::UpToDate {
            current_version: req.current_version.clone(),
            latest_version: manifest.release.version,
        });
    }

    // Always derive the release page URL from the trusted web base and signed version (never from
    // the unsigned `notes` field).
    let release_url = release_page_url(&req.endpoints.web_base, &manifest.release.version);

    Ok(UpdateCheckOutcome::Available(AvailableUpdate {
        version: manifest.release.version,
        channel: manifest.channel,
        sequence: manifest.sequence,
        target_key,
        download_url,
        release_url,
        size: target.size,
        sha256: target.sha256.clone(),
        upgrade_hint: upgrade_hint(req.product, &req.os, &req.arch, req.can_self_update),
    }))
}

/// Verifies that a target's download URL lives under the trusted release download prefix for
/// `version` (e.g. `https://github.com/niklasfp/glintdiff/releases/download/v0.2.0/<asset>`).
fn validate_release_download_url(
    web_base: &str,
    version: &str,
    download_url: &str,
) -> Result<String, UpdateError> {
    if !allowed_update_url(download_url) {
        return Err(UpdateError::verification(format!(
            "refusing disallowed download URL: {download_url}"
        )));
    }
    let base = web_base.trim_end_matches('/');
    let clean_ver = version.trim().trim_start_matches('v');
    let expected_v = format!("{base}/releases/download/v{clean_ver}/");
    let expected_bare = format!("{base}/releases/download/{clean_ver}/");
    let matches_release = download_url.starts_with(&expected_v)
        || download_url.starts_with(&expected_bare)
        || (is_loopback_http(base) && download_url.starts_with(&format!("{base}/")));
    if !matches_release {
        return Err(UpdateError::verification(format!(
            "refusing release download URL outside expected release path ({expected_v}*): {download_url}"
        )));
    }
    Ok(download_url.to_owned())
}

fn discover_prerelease_manifest_url(
    client: &Client,
    endpoints: &UpdateEndpoints,
) -> Result<String, UpdateError> {
    let api_url = endpoints.releases_api_url();
    let headers = [
        ("Accept", "application/vnd.github+json"),
        ("X-GitHub-Api-Version", "2022-11-28"),
    ];
    let body = fetch_text_bounded(client, &api_url, MAX_MANIFEST_BYTES * 2, &headers)?;
    let releases: Value = serde_json::from_str(&body)
        .map_err(|e| UpdateError::format(format!("malformed GitHub releases JSON: {e}")))?;
    let list = releases
        .as_array()
        .ok_or_else(|| UpdateError::format("GitHub releases response was not a JSON array"))?;

    let mut best: Option<(String, String)> = None;
    for rel in list {
        if rel.get("draft").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let Some(tag) = rel.get("tag_name").and_then(Value::as_str) else {
            continue;
        };
        let version = tag.strip_prefix('v').unwrap_or(tag);
        let Some(assets) = rel.get("assets").and_then(Value::as_array) else {
            continue;
        };
        let Some(manifest_asset) = assets.iter().find(|a| {
            a.get("name").and_then(Value::as_str) == Some(endpoints.manifest_asset.as_str())
        }) else {
            continue;
        };
        let Some(raw_url) = manifest_asset
            .get("browser_download_url")
            .and_then(Value::as_str)
        else {
            continue;
        };
        // A release whose link cannot be used must not hide the others.
        let Ok(resolved) = resolve_asset_url(&api_url, raw_url) else {
            continue;
        };
        let take = match &best {
            None => true,
            Some((best_ver, _)) => compare_semver(version, best_ver) == Some(Ordering::Greater),
        };
        if take {
            best = Some((version.to_owned(), resolved));
        }
    }

    best.map(|(_, url)| url).ok_or_else(|| {
        UpdateError::format("No published release with a signed latest.json manifest was found.")
    })
}

fn build_client(timeout: Duration) -> Result<Client, UpdateError> {
    Client::builder()
        .redirect(Policy::none())
        .timeout(timeout)
        .connect_timeout(timeout.min(Duration::from_secs(10)))
        .user_agent(format!("glintdiff/{APP_VERSION}"))
        .build()
        .map_err(|e| UpdateError::network(format!("could not create HTTP client: {e}")))
}

fn fetch_text_bounded(
    client: &Client,
    url: &str,
    max_bytes: usize,
    headers: &[(&str, &str)],
) -> Result<String, UpdateError> {
    fetch_bounded(client, url, max_bytes, headers)?.ok_or_else(|| {
        UpdateError::network("No signed release manifest (latest.json) is published yet.")
    })
}

/// Fetches `initial_url` as text, following redirects; `None` when the server answers 404.
fn fetch_bounded(
    client: &Client,
    initial_url: &str,
    max_bytes: usize,
    headers: &[(&str, &str)],
) -> Result<Option<String>, UpdateError> {
    let resp = get_following_redirects(client, initial_url, header_map(headers)?, None)?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(UpdateError::network(format!(
            "release server returned HTTP {}",
            status.as_u16()
        )));
    }

    let mut buf = Vec::new();
    resp.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| UpdateError::network(format!("reading release manifest: {e}")))?;
    if buf.len() > max_bytes {
        return Err(UpdateError::format(format!(
            "release manifest exceeds maximum allowed size ({max_bytes} bytes)"
        )));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| UpdateError::format("release manifest is not valid UTF-8"))
}

fn header_map<K: AsRef<str>, V: AsRef<str>>(headers: &[(K, V)]) -> Result<HeaderMap, UpdateError> {
    let mut map = HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        let (name, value) = (name.as_ref(), value.as_ref());
        let invalid = || UpdateError::format(format!("invalid request header: {name}"));
        map.append(
            HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid())?,
            HeaderValue::from_str(value).map_err(|_| invalid())?,
        );
    }
    Ok(map)
}

/// Requests `initial_url` and follows its redirects by hand, whatever status the last answer
/// has: only an address [`allowed_update_url`] accepts, never from HTTPS to anything else, no
/// redirect at all from a loopback address, and at most [`MAX_REDIRECTS`] of them, all within
/// `limit`. What identifies the caller goes to the first address only.
fn get_following_redirects(
    client: &Client,
    initial_url: &str,
    mut headers: HeaderMap,
    limit: Option<Limit>,
) -> Result<Response, UpdateError> {
    if !allowed_update_url(initial_url) {
        return Err(UpdateError::verification(format!(
            "refusing disallowed update URL: {initial_url}"
        )));
    }
    let started_https = initial_url.starts_with("https://");
    let mut current_url = initial_url.to_string();

    for _ in 0..=MAX_REDIRECTS {
        if started_https && !current_url.starts_with("https://") {
            return Err(UpdateError::verification(format!(
                "refusing HTTPS downgrade to {current_url}"
            )));
        }
        let mut request = client.get(&current_url).headers(headers.clone());
        if let Some(limit) = limit {
            let left = limit.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(UpdateError::network(TIMED_OUT));
            }
            // The timeout of a request covers all of it, its body included, where the client's
            // is for each wait. The shorter of the two has to win.
            if left <= limit.stall {
                request = request.timeout(left);
            }
        }
        let resp = request.send().map_err(classify_reqwest_error)?;
        let status = resp.status().as_u16();
        // Not every 3xx is a redirect: 304 answers a request that named what it already has.
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Ok(resp);
        }
        if is_loopback_http(&current_url) {
            return Err(UpdateError::verification(format!(
                "refusing redirect ({status}) on loopback update URL"
            )));
        }
        let location = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                UpdateError::verification(format!("refusing redirect {status} without an address"))
            })?;
        let next_url = resolve_redirect_url(&current_url, location)?;
        if started_https && !next_url.starts_with("https://") {
            return Err(UpdateError::verification(format!(
                "refusing redirect from HTTPS to non-HTTPS target: {next_url}"
            )));
        }
        for name in [AUTHORIZATION, PROXY_AUTHORIZATION, COOKIE] {
            headers.remove(name);
        }
        current_url = next_url;
    }

    Err(UpdateError::verification(
        "refusing more redirects while contacting GitHub Releases",
    ))
}

/// How long a request of the in-place updater may take.
#[derive(Clone, Copy)]
struct Limit {
    /// When all of it has to be over, its redirects and its body included.
    deadline: Instant,
    /// How long the client waits for the answer, or for the next bytes of it.
    stall: Duration,
}

/// The answer to a request of the in-place updater, its body still to be read.
pub struct UpdateResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Box<dyn Read + Send>,
}

/// Requests for an updater that reads and verifies the answers itself (`rune-update` in the
/// desktop app), under the rules of [`get_following_redirects`]. The bytes are as the server sent
/// them and nothing here vouches for them.
pub struct UpdateHttp {
    client: Client,
    stall: Duration,
}

impl UpdateHttp {
    pub fn new() -> Result<Self, UpdateError> {
        Self::with_stall_timeout(STALL_TIMEOUT)
    }

    pub(super) fn with_stall_timeout(stall: Duration) -> Result<Self, UpdateError> {
        Ok(Self {
            client: build_client(stall)?,
            stall,
        })
    }

    /// Requests `url` and returns the answer whatever its status. `timeout` bounds all of it, the
    /// redirects and the body included, and a server that sends nothing is given up on after
    /// [`STALL_TIMEOUT`]. Only a body that stops arriving just before the end of a longer
    /// `timeout` is waited for past it, by [`STALL_TIMEOUT`] at most.
    pub fn get(
        &self,
        url: &str,
        headers: &[(String, String)],
        timeout: Duration,
    ) -> Result<UpdateResponse, UpdateError> {
        // A timeout too long for the clock is none.
        let limit = Instant::now().checked_add(timeout).map(|deadline| Limit {
            deadline,
            stall: self.stall,
        });
        let resp = get_following_redirects(&self.client, url, header_map(headers)?, limit)?;
        let text = |(name, value): (&HeaderName, &HeaderValue)| {
            Some((name.as_str().to_string(), value.to_str().ok()?.to_string()))
        };
        Ok(UpdateResponse {
            status: resp.status().as_u16(),
            headers: resp.headers().iter().filter_map(text).collect(),
            body: Box::new(BodyUntil {
                body: resp,
                deadline: limit.map(|limit| limit.deadline),
            }),
        })
    }
}

/// A body that can be read until `deadline`.
struct BodyUntil {
    body: Response,
    deadline: Option<Instant>,
}

impl Read for BodyUntil {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.deadline.is_some_and(|at| Instant::now() >= at) {
            return Err(io::Error::new(io::ErrorKind::TimedOut, TIMED_OUT));
        }
        self.body.read(buf)
    }
}

fn resolve_redirect_url(current_url: &str, location: &str) -> Result<String, UpdateError> {
    if location.starts_with('/') && !location.starts_with("//") {
        let (scheme, rest) = current_url
            .split_once("://")
            .ok_or_else(|| UpdateError::format(format!("invalid redirect base: {current_url}")))?;
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let candidate = format!("{scheme}://{authority}{location}");
        return resolve_asset_url(current_url, &candidate);
    }
    resolve_asset_url(current_url, location)
}

const TIMED_OUT: &str = "request timed out while contacting GitHub Releases";

fn classify_reqwest_error(err: reqwest::Error) -> UpdateError {
    if err.is_timeout() {
        UpdateError::network(TIMED_OUT)
    } else if err.is_connect() {
        UpdateError::network("could not reach GitHub Releases (offline or connection refused)")
    } else {
        UpdateError::network(format!("could not reach GitHub Releases: {err}"))
    }
}
